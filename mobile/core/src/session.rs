//! The phone's layer over the remote client's session
//! (`hal-remote-client`): its plugin views ([`Phone`], the session's
//! [`Extension`]) and its UniFFI shapes of what changed. The connection,
//! projects, threads and transcripts are the client's; this makes the
//! phone's views of them.

use std::sync::Arc;

use hal_remote_client::{self as client, ExtOut, Extension};
use hal_remote_proto::{self as proto, Event, ReplyResult, Request};

use crate::Secret;
use crate::detail::DetailUpdate;
use crate::mounted::{
    InputEvent, LinkPanel, Mounted, OpenUrl, PanelInfo, PhoneCatalog, RawViews, UiCommands,
};
use crate::ui_tree::{Theme, UiRows, UiScene, ViewUpdate};
use crate::views::{ConnectionState, NotificationInfo, ProjectInfo, ThreadInfo, TranscriptPatch};

/// The phone's session: the remote client's, with the phone's plugin views.
pub(crate) type Session = client::Session<Phone>;

/// A session as the phone makes one: it asks for the archive
/// ([`proto::Feature::ThreadArchive`]), and for items' rich fields with the
/// whole of what's cut short ([`proto::Feature::RichItems`],
/// [`proto::Feature::ItemDetail`]) and PDFs ([`proto::Feature::Documents`]),
/// and to start threads as a role ([`proto::Feature::Roles`]).
/// Opening a thread still marks it seen.
/// `secrets`: the app shows secret requests ([`proto::Feature::SecretRequests`]).
pub(crate) fn session(
    device_name: String,
    mode: proto::Mode,
    hosts: proto::Hosts,
    secrets: bool,
) -> Session {
    Session::new(options(device_name, mode, hosts, secrets), Phone::default())
}

fn options(
    device_name: String,
    mode: proto::Mode,
    hosts: proto::Hosts,
    secrets: bool,
) -> client::Options {
    let mut features = match mode {
        proto::Mode::Full => vec![
            proto::Feature::ThreadArchive,
            proto::Feature::Projectless,
            proto::Feature::ThreadsListed,
            proto::Feature::RichItems,
            proto::Feature::ItemDetail,
            proto::Feature::Documents,
            proto::Feature::Mentions,
            proto::Feature::Roles,
        ],
        proto::Mode::Notifications => vec![proto::Feature::Projectless],
    };
    if secrets {
        features.push(proto::Feature::SecretRequests);
    }
    client::Options { device_name, mode, hosts, features }
}

/// The secret this device's connections are keyed by. Neither is ever sent:
/// it keys the Noise handshake ([`proto::secure`]).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Credentials {
    /// What an earlier pairing returned.
    Device { device_id: String, token: Arc<Secret> },
    /// The one-time code from a pairing link.
    PairingCode { code: Arc<Secret> },
}

impl From<Credentials> for client::Credentials {
    fn from(credentials: Credentials) -> Self {
        match credentials {
            Credentials::Device { device_id, token } => {
                client::Credentials::Device { device_id, token: token.0.clone() }
            }
            Credentials::PairingCode { code } => {
                client::Credentials::PairingCode { code: code.0.clone() }
            }
        }
    }
}

/// Where a Mac can be reached (see the proto's "Paths"). Not secret: the app
/// keeps it with the pairing and passes it back to [`crate::HalClient::set_server`].
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct MacPaths {
    /// The Mac's id (16 hex digits): how Bonjour answers are matched to it.
    pub mac_id: String,
    /// The Tailscale path, `<mac>.<tailnet>.ts.net:<port>`.
    pub tailnet: Option<String>,
    /// The last local-network address known, `<ip>:<port>`.
    pub lan: Option<String>,
}

impl From<MacPaths> for client::ServerPaths {
    fn from(paths: MacPaths) -> Self {
        client::ServerPaths { server_id: paths.mac_id, tailnet: paths.tailnet, lan: paths.lan }
    }
}

impl From<client::ServerPaths> for MacPaths {
    fn from(paths: client::ServerPaths) -> Self {
        MacPaths { mac_id: paths.server_id, tailnet: paths.tailnet, lan: paths.lan }
    }
}

impl From<client::Connection> for ConnectionState {
    fn from(connection: client::Connection) -> Self {
        use client::Connection as C;
        match connection {
            C::NotPaired => ConnectionState::NotPaired,
            C::Connecting { attempt } => ConnectionState::Connecting { attempt },
            C::Pairing { code, confirmed } => ConnectionState::Pairing { code, confirmed },
            C::Connected { host_name, host_version } => {
                ConnectionState::Connected { host_name, host_version }
            }
            C::Waiting { attempt, retry_in_ms, error, unknown_device } => {
                ConnectionState::Waiting { attempt, retry_in_ms, error, unknown_device }
            }
            C::Paused => ConnectionState::Paused,
            C::Refused { message } => ConnectionState::Refused { message },
            C::Unreachable { reason } => ConnectionState::Unreachable { reason },
        }
    }
}

impl From<client::Error> for crate::ClientError {
    fn from(error: client::Error) -> Self {
        use crate::ClientError as E;
        match error {
            client::Error::NotConnected => E::NotConnected,
            client::Error::Disconnected => E::Disconnected,
            client::Error::Host { reason } if reason == proto::UPLOAD_LOST => {
                E::Host { reason: proto::UPLOAD_LOST_MESSAGE.into() }
            }
            client::Error::Host { reason } => E::Host { reason },
            client::Error::Unexpected => E::Unexpected,
            client::Error::Cancelled => E::Cancelled,
            client::Error::AlreadySent => E::AlreadySent,
            client::Error::Expired => E::Expired,
            client::Error::TooManyWaiting => E::TooManyWaiting,
            client::Error::Unconfirmed => E::Unconfirmed,
            // Only for a desktop's new threads (`exact_new_threads`).
            client::Error::ProjectGone => {
                E::Host { reason: client::Error::ProjectGone.to_string() }
            }
            client::Error::NotGranted { reason } => E::Host { reason },
        }
    }
}

/// Everything that changed since the app last took changes.
#[derive(Clone, Debug, Default, PartialEq, uniffi::Record)]
pub struct Changes {
    pub connection: Option<ConnectionState>,
    /// Every project, when any changed.
    pub projects: Option<Vec<ProjectInfo>>,
    /// Threads added or changed.
    pub threads: Vec<ThreadInfo>,
    /// Threads gone (deleted, archived, or the app unpaired).
    pub removed_threads: Vec<String>,
    /// The Mac's archive changed (a thread archived, restored or deleted,
    /// there or on another device): load an archive list shown again
    /// ([`crate::HalClient::archived_threads`]).
    pub archive_changed: bool,
    /// Open threads whose transcripts changed.
    pub transcripts: Vec<TranscriptPatch>,
    pub notifications: Vec<NotificationInfo>,
    /// Threads whose notification should be cleared (answered prompt, new turn,
    /// or removed thread).
    pub withdrawn_notifications: Vec<String>,
    /// Mounted plugin views whose trees changed, or that went.
    pub views: Vec<ViewUpdate>,
    /// Vector scenes the views' trees name, new since the last take: keep
    /// them by key until no tree names them.
    pub scenes: Vec<UiScene>,
    /// A plugin view asked to copy this: put it on the clipboard.
    pub copy_text: Option<String>,
    /// What the Mac's plugins offer (code block languages, panels with a
    /// phone layout), when it changed.
    pub catalog: Option<PhoneCatalog>,
    /// Rows of the views' lazy lists that arrived.
    pub rows: Vec<UiRows>,
    /// Views whose commands (their ⋮ menu) changed.
    pub commands: Vec<UiCommands>,
    /// A tap on a view needed something only the Mac can allow: say so
    /// on that view.
    pub refused: Vec<CapabilityNotice>,
    /// A tap on a view opened this conversation: open it.
    pub open_thread: Option<String>,
    /// A tap on a view opened this web page: open it in its panel, else
    /// the browser.
    pub open_url: Option<OpenUrl>,
    /// Terminals in views with new output: fetch the shown ones' screens
    /// again ([`crate::HalClient::terminal_screen`]).
    pub terminals: Vec<TerminalChanged>,
    /// The messages and new threads not answered yet (by their ops, in op
    /// order), when that list or whether one went out changed: `None` means no
    /// change, `Some([])` means none remain.
    pub held: Option<Vec<HeldOp>>,
    /// Item details asked for ([`crate::HalClient::request_detail`]) that
    /// are loading, loaded, failed or out of date, the latest of each. Apply
    /// them after `transcripts`.
    #[uniffi(default = [])]
    pub details: Vec<DetailUpdate>,
    /// The Mac's plugins changed (they finished loading after a restart, or
    /// one was added, updated or removed): ask again for the plugin icons
    /// (`"<plugin id>/<name>"`) shown. Defaults to false in Kotlin and Swift.
    #[uniffi(default = false)]
    pub plugins_changed: bool,
}

/// A message or new thread not answered yet ([`Changes::held`]).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct HeldOp {
    pub op: String,
    /// It went out at least once: the Mac may have run it, so it can't be
    /// cancelled ([`crate::HalClient::cancel_held`]).
    pub sent: bool,
}

impl From<client::HeldOp> for HeldOp {
    fn from(h: client::HeldOp) -> Self {
        HeldOp { op: h.op, sent: h.sent }
    }
}

/// A tap on a plugin view needed a capability the user hasn't given the
/// plugin on the Mac: nothing was asked, and the plugin was refused.
/// `reason` says to allow it on the Mac first.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct CapabilityNotice {
    /// The view the tap was in, when the Mac knows.
    pub view: Option<u64>,
    pub plugin: String,
    /// Its name on the Mac ("threads", "process", "read-files"…).
    pub capability: String,
    pub reason: String,
}

/// A terminal of a view has new output ([`Changes::terminals`]).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct TerminalChanged {
    pub view: u64,
    pub process: String,
}

/// What the phone keeps beyond the client's session: plugin views, their
/// scenes, the catalog and theme, and what views' taps set off for the app.
#[derive(Debug, Default)]
pub(crate) struct Phone {
    mounted: Mounted,
    refused: Vec<CapabilityNotice>,
    open_thread: Option<String>,
    /// A web page a tap opened, and whether the plugin asked for the browser.
    open_url: Option<(String, bool)>,
    terminals: Vec<TerminalChanged>,
    /// The Mac's plugins changed since the app last took changes.
    plugins_changed: bool,
}

/// Replies: which code blocks plugins draw changes how they read.
fn is_reply(item: &proto::Item) -> bool {
    matches!(&item.kind, proto::ItemKind::Assistant { .. })
}

impl Phone {
    /// Draw replies again if which of their code blocks plugins draw changed
    /// from `before`. Nothing else in a catalog shows in a transcript.
    fn redraw_fences(&self, before: &proto::Catalog, out: &mut ExtOut) {
        if before.fences != self.mounted.catalog().fences {
            out.redraw(is_reply);
        }
    }
}

/// `hal` tool calls: their rows name the Mac's plugins.
fn is_hal_call(item: &proto::Item) -> bool {
    matches!(&item.kind, proto::ItemKind::Tool(tool) if tool.name == hal_call::TOOL)
}

impl Extension for Phone {
    fn welcome(&mut self, host_version: &str, catalog: Option<proto::Catalog>, out: &mut ExtOut) {
        let before = self.mounted.catalog();
        let mounts = self.mounted.welcome(host_version, catalog);
        self.redraw_fences(&before, out);
        // The plugin views it shows, mounted again.
        for request in mounts {
            let Request::MountView { view, .. } = &request else { continue };
            let view = *view;
            out.send(request, Some(view));
        }
    }

    fn event(&mut self, event: Event, out: &mut ExtOut) {
        let changed = match event {
            Event::View { view, rev, plugin, nodes } => {
                let (changed, requests) = self.mounted.tree(view, rev, plugin, nodes);
                for request in requests {
                    out.send(request, None);
                }
                // Panels in slots it shows again mount again.
                for (view, request) in self.mounted.remount_shown(view) {
                    out.send(request, Some(view));
                }
                changed
            }
            Event::ListRows { view, list, rows } => self.mounted.rows(view, list, rows),
            Event::ViewCommands { view, commands } => self.mounted.set_commands(view, commands),
            Event::CapabilityRefused { view, plugin, capability, reason } => {
                self.refused.push(CapabilityNotice { view, plugin, capability, reason });
                true
            }
            Event::OpenThread { thread, .. } => {
                self.open_thread = Some(thread);
                true
            }
            Event::OpenUrl { url, browser, .. } => {
                self.open_url = Some((url, browser));
                true
            }
            Event::TerminalOutput { view, process } => {
                let changed = TerminalChanged { view, process };
                if !self.terminals.contains(&changed) {
                    self.terminals.push(changed);
                }
                true
            }
            Event::Scene { plugin, name, version, scene } => {
                self.mounted.scene(plugin, name, version, scene);
                true
            }
            Event::ViewGone { view, reason, not_offered, .. } => {
                self.mounted.view_gone(view, reason, not_offered)
            }
            Event::Catalog(catalog) => {
                let before = self.mounted.catalog();
                if !self.mounted.set_catalog(catalog) {
                    return;
                }
                // Views the Mac didn't offer before (its plugins loading
                // after a restart) mount again now that it does.
                for (view, request) in self.mounted.remount_offered() {
                    out.send(request, Some(view));
                }
                self.redraw_fences(&before, out);
                true
            }
            Event::CopyText { text, .. } => {
                self.mounted.copy(text);
                true
            }
            // The session's own.
            _ => false,
        };
        if changed {
            out.changed();
        }
    }

    fn plugins_changed(&mut self, out: &mut ExtOut) {
        // Their `hal call` rows name plugins: draw those again.
        out.redraw(is_hal_call);
        // A plugin without phone panels changes no catalog: its icons
        // follow its name.
        self.plugins_changed = true;
    }

    /// Only mounts are tagged (by view): an error ends the view.
    fn reply(&mut self, view: u64, result: ReplyResult, out: &mut ExtOut) {
        if let ReplyResult::Error(reason) = result
            && self.mounted.view_gone(view, reason, false)
        {
            out.changed();
        }
    }

    fn clear(&mut self) {
        self.mounted.forget();
    }
}

/// What the phone does with its session beyond the client's own calls.
pub(crate) trait PhoneSession {
    /// Mount a plugin view; returns its handle. Mounted again after each
    /// reconnect, until [`PhoneSession::unmount_view`].
    fn mount_view(
        &mut self,
        show: String,
        props: String,
        width: f32,
        height: f32,
        project: Option<String>,
        thread: Option<String>,
    ) -> u64;
    /// Mount the panel in slot `slot` of view `parent`; returns its
    /// handle. It goes with its parent.
    fn mount_slot(
        &mut self,
        parent: u64,
        slot: String,
        show: String,
        props: String,
        width: f32,
        height: f32,
    ) -> u64;
    /// The panel a web link opens in (see [`Mounted::link_panel`]).
    fn link_panel(&self, url: &str) -> Option<LinkPanel>;
    /// The drawer's panels (see [`Mounted::app_panels`]).
    fn app_panels(&self) -> Vec<PanelInfo>;
    /// The panels beside a conversation in `project` (see
    /// [`Mounted::panels_for`]).
    fn panels_for(&self, project: &str) -> Vec<PanelInfo>;
    fn resize_view(&mut self, view: u64, width: f32, height: f32);
    fn unmount_view(&mut self, view: u64);
    /// A text input did `event`: kept, and told the Mac when connected
    /// (after a reconnect the core sends it again itself).
    fn view_input(
        &mut self,
        view: u64,
        input: String,
        text: String,
        cursor: u32,
        event: InputEvent,
    );
    /// Ask for the rows of a view's list on screen that the core lacks.
    fn list_rows(&mut self, view: u64, list: &str, start: u32, count: u32);
    fn run_view_command(&mut self, view: u64, command: String);
    /// A handler fired: dropped while disconnected (the tree it came from
    /// is stale by the time a new one comes).
    fn view_action(&mut self, view: u64, action: String);
    fn set_theme(&mut self, theme: Theme);
    fn mounted(&mut self) -> &mut Mounted;
    /// Everything that changed since last time, with transcripts still raw:
    /// [`RawChanges::finish`] parses their markdown, outside any lock. The
    /// next change wakes the app again.
    fn take_raw_changes(&mut self) -> RawChanges;
    /// [`PhoneSession::take_raw_changes`], finished.
    #[cfg(test)]
    fn take_phone_changes(&mut self) -> Changes {
        self.take_raw_changes().finish()
    }
}

impl PhoneSession for Session {
    fn mount_view(
        &mut self,
        show: String,
        props: String,
        width: f32,
        height: f32,
        project: Option<String>,
        thread: Option<String>,
    ) -> u64 {
        let mounted = &mut self.ext_mut().mounted;
        let (view, request) = mounted.mount(show, props, width, height, project, thread, None);
        self.send_tagged(request, Some(view));
        view
    }

    fn mount_slot(
        &mut self,
        parent: u64,
        slot: String,
        show: String,
        props: String,
        width: f32,
        height: f32,
    ) -> u64 {
        let slot = Some(proto::SlotOf { parent, id: slot });
        let mounted = &mut self.ext_mut().mounted;
        let (view, request) = mounted.mount(show, props, width, height, None, None, slot);
        self.send_tagged(request, Some(view));
        view
    }

    fn link_panel(&self, url: &str) -> Option<LinkPanel> {
        self.ext().mounted.link_panel(url)
    }

    fn app_panels(&self) -> Vec<PanelInfo> {
        self.ext().mounted.app_panels()
    }

    fn panels_for(&self, project: &str) -> Vec<PanelInfo> {
        self.ext().mounted.panels_for(project)
    }

    fn resize_view(&mut self, view: u64, width: f32, height: f32) {
        if let Some(request) = self.ext_mut().mounted.resize(view, width, height) {
            self.send_tagged(request, None);
        }
    }

    fn unmount_view(&mut self, view: u64) {
        if let Some(request) = self.ext_mut().mounted.unmount(view) {
            self.send_tagged(request, None);
        }
    }

    fn view_input(
        &mut self,
        view: u64,
        input: String,
        text: String,
        cursor: u32,
        event: InputEvent,
    ) {
        if let Some(request) = self.ext_mut().mounted.input(view, input, text, cursor, event) {
            self.send_tagged(request, None);
        }
    }

    fn list_rows(&mut self, view: u64, list: &str, start: u32, count: u32) {
        if !self.ready() {
            return;
        }
        for request in self.ext_mut().mounted.list_rows(view, list, start, count) {
            self.send_tagged(request, None);
        }
    }

    fn run_view_command(&mut self, view: u64, command: String) {
        if let Some(request) = self.ext_mut().mounted.run_command(view, command) {
            self.send_tagged(request, None);
        }
    }

    fn view_action(&mut self, view: u64, action: String) {
        if let Some(request) = self.ext_mut().mounted.action(view, action) {
            self.send_tagged(request, None);
        }
    }

    fn set_theme(&mut self, theme: Theme) {
        self.ext_mut().mounted.set_theme(theme);
        self.wake();
    }

    fn mounted(&mut self) -> &mut Mounted {
        &mut self.ext_mut().mounted
    }

    fn take_raw_changes(&mut self) -> RawChanges {
        let changes = self.take_changes();
        let plugins = self.plugins();
        let phone = self.ext_mut();
        let open_url = phone.open_url.take().map(|(url, browser)| {
            let panel = if browser { None } else { phone.mounted.link_panel(&url) };
            OpenUrl { url, panel }
        });
        let phone_changes = Changes {
            connection: changes.connection.map(ConnectionState::from),
            projects: changes
                .projects
                .map(|projects| projects.into_iter().map(ProjectInfo::from).collect()),
            threads: changes.threads.into_iter().map(ThreadInfo::from).collect(),
            removed_threads: changes.removed_threads,
            archive_changed: changes.archive_changed,
            transcripts: Vec::new(),
            notifications: changes.notifications.into_iter().map(NotificationInfo::from).collect(),
            withdrawn_notifications: changes.withdrawn_notifications,
            views: Vec::new(),
            scenes: Vec::new(),
            copy_text: None,
            catalog: None,
            rows: Vec::new(),
            commands: Vec::new(),
            refused: std::mem::take(&mut phone.refused),
            open_thread: phone.open_thread.take(),
            open_url,
            terminals: std::mem::take(&mut phone.terminals),
            held: changes.held.map(|ops| ops.into_iter().map(HeldOp::from).collect()),
            details: changes.details.into_iter().filter_map(DetailUpdate::from_client).collect(),
            plugins_changed: std::mem::take(&mut phone.plugins_changed),
        };
        RawChanges {
            changes: phone_changes,
            transcripts: changes.transcripts,
            plugins,
            catalog: phone.mounted.catalog(),
            views: phone.mounted.take(),
        }
    }
}

/// [`Changes`] whose transcript items and plugin views aren't the apps'
/// model yet.
pub(crate) struct RawChanges {
    changes: Changes,
    transcripts: Vec<client::RawPatch>,
    plugins: Arc<[proto::PluginName]>,
    catalog: Arc<proto::Catalog>,
    views: RawViews,
}

impl RawChanges {
    /// Make the item views (parsing markdown) and fold the plugin views'
    /// trees: the slow part, done unlocked.
    pub(crate) fn finish(mut self) -> Changes {
        let transcripts = self
            .transcripts
            .into_iter()
            .map(|patch| TranscriptPatch::from_raw(patch, &self.plugins, &self.catalog.fences))
            .collect();
        let copy_text = self.views.copy_text.take();
        let catalog = self.views.catalog.take();
        let commands = std::mem::take(&mut self.views.commands);
        let (views, rows, scenes) = self.views.finish();
        Changes { transcripts, views, scenes, copy_text, catalog, rows, commands, ..self.changes }
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
