//! What a client that asks for more gets (see the crate's "Features"): the
//! fields that let it draw a transcript the way the desktop draws its own,
//! and the detail it fetches only when the user opens an item.
//!
//! All of it is negotiated per connection. A connection that didn't ask
//! (every phone app so far) never sees any of it, so its payloads stay as
//! small as they were.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::is_false;

/// Something a client may ask for in its hello, beyond the base protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feature {
    /// [`crate::Item::meta`] on every item sent.
    RichItems,
    /// [`crate::Request::ItemDetail`].
    ItemDetail,
    /// Opening a thread doesn't mark it seen; [`crate::Request::MarkSeen`]
    /// does.
    SeenApart,
    /// Every turn-finished and needs-input [`crate::Event::Notify`], even
    /// when the host's own user is at it: the client (another computer
    /// rather than a phone) applies its own focus policy. Without it the
    /// host holds back alerts for turns not sent from the client while its
    /// user had input in the last two minutes, as it does for phones.
    AllAlerts,
    /// Not something to grant so much as something the client says: it is
    /// another computer running Halicarnassus (windowed or headless), not a
    /// phone. The host words what it sends as coming from Halicarnassus on
    /// that computer, and a turn sent from it doesn't make phones alert: the
    /// user is at that computer. Separate from [`Feature::AllAlerts`], which
    /// is only about which alerts the client hears.
    Computer,
    /// The paired computer's own desktop panels, drawn by it: its computer
    /// catalog ([`crate::Welcome::computer_catalog`],
    /// [`crate::Event::ComputerCatalog`]), [`crate::FormFactor::Desktop`]
    /// mounts, [`crate::Request::ViewKey`], and the events for what a
    /// panel's effects open or show on the client ([`crate::Event::Open`],
    /// [`crate::Event::ViewScroll`], [`crate::Event::FileViewScroll`],
    /// [`crate::Event::ViewFocus`],
    /// [`crate::Event::ViewKeys`], [`crate::Event::CopyImage`],
    /// [`crate::Event::Toast`]).
    ///
    /// **Not granted by negotiation alone.** A host grants it to a
    /// [`Feature::Computer`] connection whose device paired as a computer
    /// (a computer has full use of its host's threads already: pairing one
    /// is the user's decision), never to a phone's. Without it a host sends
    /// none of the above, and refuses desktop mounts as it always has; an
    /// older host never grants it.
    DesktopViews,
    /// Interactive terminals on the host ([`crate::term`]): attaching to a
    /// terminal a desktop view shows, its live screen as frames, and input.
    /// **Granted only with [`Feature::DesktopViews`]**, so only to a device
    /// paired as a computer; never to a phone.
    TerminalInput,
    /// Opening a new terminal on the host ([`crate::Request::TerminalCreate`]).
    /// **Granted only with [`Feature::TerminalInput`].**
    TerminalCreate,
    /// Closing a terminal's last view on the client ends its shell on the
    /// host, unless something there still needs it
    /// ([`crate::Request::TerminalClose`]).
    /// **Granted only with [`Feature::TerminalInput`].** Without it, closing
    /// detaches and the shell parks, as before.
    TerminalClose,
    /// Desktop views' events that carry a payload: hover callbacks, slider
    /// stops, split sizes, drags and drops, and keys a text input intercepts
    /// ([`crate::Request::ViewHover`], [`crate::Request::ViewSlide`],
    /// [`crate::Request::ViewSplit`], [`crate::Request::ViewDrop`],
    /// [`crate::Request::ViewInputKey`], [`crate::Event::ViewBehaviours`], and the
    /// handlers, `intercept` and `min_size` fields a tree carries for them).
    ///
    /// Granted only together with [`Feature::DesktopViews`]. Without it a host
    /// sends none of the above and a client sends none of those requests; an
    /// older host never grants it.
    DesktopEvents,
    /// Archived threads beyond the list ([`crate::Request::Archived`], which
    /// every host answers): paging and scoping that list, reading an
    /// archived thread's transcript ([`crate::Request::OpenArchived`],
    /// [`crate::Request::EarlierArchived`]), archiving, restoring and
    /// deleting ([`crate::Request::ArchiveThread`],
    /// [`crate::Request::UnarchiveThread`],
    /// [`crate::Request::DeleteArchivedThread`]), and
    /// [`crate::Event::ArchivedChanged`] whenever the archive changes.
    /// Granted to any client that asks, phones included; an older host
    /// never grants it.
    ThreadArchive,
    /// Conversations with no project: the "No project" group in
    /// [`crate::Event::Projects`] ([`crate::Project::projectless`], keyed
    /// [`crate::PROJECTLESS_KEY`]), its threads and their archive entries,
    /// and [`crate::NewThread::projectless`]. Without it a host keeps them
    /// all off the connection, as it did before; an older host never grants
    /// it, so a client offers no "No project" choice to one.
    Projectless,
    /// `hal` commands forwarded from the client's threads
    /// ([`crate::Request::Hal`]), and replies to them
    /// ([`crate::Event::ThreadMessage`]). **Granted only with
    /// [`Feature::DesktopViews`]**, so only to a device paired as a
    /// computer; an older host never grants it.
    HalCommands,
    /// Agents can ask this desktop to list its workspaces or show a pane.
    AgentPanes,
    /// [`crate::ThreadSummary::secret_requests`] shown as a password box,
    /// answered with [`crate::Request::AnswerSecret`]. Granted to any client
    /// that asks; an older host never grants it.
    SecretRequests,
    /// The composer's lists from the host: its slash commands and skills
    /// ([`crate::Request::Commands`]) and its project files
    /// ([`crate::Request::SearchFiles`]). Granted to any client that asks;
    /// an older host never grants it.
    Completion,
    /// The thread actions a local thread has, on the host's threads
    /// ([`crate::Request::ThreadOp`]: rename, background, fork, stopping a
    /// background task, sending a queued message now), and
    /// [`ItemMeta::forkable`] on items. Granted to any client that asks; an
    /// older host never grants it, so a client offers none of them.
    ThreadOps,
    /// The host's approval cards and its own notifications, sent as they
    /// change and answered from the client ([`crate::Event::Approvals`],
    /// [`crate::Event::AppNotifications`]). Granted to any client that
    /// asks; an older host never grants it, so a client shows none.
    Approvals,
    /// Adding and removing the host's project folders
    /// ([`crate::Request::AddProject`], [`crate::Request::RemoveProject`]).
    /// Granted to any client that asks; an older host never grants it, so a
    /// client offers neither.
    Projects,
    /// A PDF an item names, served whole ([`crate::Request::Document`],
    /// for the refs in [`crate::Tool::documents`]), so the client can open
    /// it. Granted to any client that asks; an older host never grants it
    /// and sends no such refs, so a client opens none.
    Documents,
    /// [`crate::Event::ThreadsListed`] after the last thread a connection's
    /// start sends, so the client drops the threads it held that the new
    /// list left out (archived or deleted while it was away). Granted to any
    /// client that asks; an older host never sends it, and a client keeps
    /// what it held.
    ThreadsListed,
    /// Selected references on both send paths and project issue search.
    Mentions,
    /// [`crate::NewThread::role`]. Granted to any client that asks; an
    /// older host never grants it, so a client offers no role for a new
    /// thread there.
    Roles,
    /// One this peer doesn't know (from a newer one): never granted.
    #[serde(other)]
    Unknown,
}

impl Feature {
    /// Every feature this build knows, which a host grants when asked.
    pub const ALL: [Feature; 23] = [
        Feature::RichItems,
        Feature::ItemDetail,
        Feature::SeenApart,
        Feature::AllAlerts,
        Feature::Computer,
        Feature::DesktopViews,
        Feature::TerminalInput,
        Feature::TerminalCreate,
        Feature::TerminalClose,
        Feature::DesktopEvents,
        Feature::ThreadArchive,
        Feature::Projectless,
        Feature::HalCommands,
        Feature::SecretRequests,
        Feature::Completion,
        Feature::ThreadOps,
        Feature::Approvals,
        Feature::Projects,
        Feature::Documents,
        Feature::ThreadsListed,
        Feature::Mentions,
        Feature::AgentPanes,
        Feature::Roles,
    ];

    /// The features of `asked` that `known` has too, once each, in
    /// [`Feature::ALL`]'s order: what a client takes a welcome to have
    /// granted, and what a host grants before its own checks (it drops
    /// [`Feature::DesktopViews`] unless the device may use panels, and
    /// what needs it with it: [`Feature::prune`]).
    ///
    /// A feature that needs another ([`Feature::requires`]) is left out
    /// unless that one is in too.
    pub fn granted(asked: &[Feature], known: &[Feature]) -> Vec<Feature> {
        let mut features: Vec<Feature> =
            Feature::ALL.into_iter().filter(|f| asked.contains(f) && known.contains(f)).collect();
        Feature::prune(&mut features);
        features
    }

    /// The feature this one is granted only with.
    pub fn requires(self) -> Option<Feature> {
        match self {
            Feature::TerminalInput
            | Feature::DesktopEvents
            | Feature::HalCommands
            | Feature::AgentPanes => Some(Feature::DesktopViews),
            Feature::TerminalCreate | Feature::TerminalClose => Some(Feature::TerminalInput),
            _ => None,
        }
    }

    /// Drops every feature whose [`Feature::requires`] isn't there, so
    /// taking one away (a host refusing [`Feature::DesktopViews`]) takes
    /// what depends on it too. Keeps [`Feature::ALL`]'s order.
    pub fn prune(features: &mut Vec<Feature>) {
        let mut kept: Vec<Feature> = Vec::with_capacity(features.len());
        for feature in Feature::ALL {
            if features.contains(&feature) && feature.requires().is_none_or(|r| kept.contains(&r)) {
                kept.push(feature);
            }
        }
        *features = kept;
    }
}

/// How long [`ItemMeta::preview`] may be, in bytes.
pub const PREVIEW_LIMIT: usize = 240;
/// The most one [`DetailChunk`] carries, in bytes.
pub const DETAIL_CHUNK: usize = 256 * 1024;
/// The most of one item's detail a host serves, in bytes: past it the
/// detail ends, [`DetailChunk::truncated`].
pub const MAX_DETAIL: usize = 8 * 1024 * 1024;

/// What a [`crate::Feature::RichItems`] connection gets with each item.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemMeta {
    /// Goes up whenever the item changes (a host-wide counter, not one per
    /// item; it starts again when the host restarts). Detail requests name
    /// it, so a reply for an older version can be told apart.
    pub rev: u64,
    /// How its row reads collapsed: a tool's one-line summary, a message's
    /// first line.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// The start of its text (a reply, a tool's output), one line, at most
    /// [`PREVIEW_LIMIT`] bytes.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub preview: String,
    pub status: ItemStatus,
    /// Still coming in (a reply or thinking that streams, a tool whose input
    /// is still partial).
    #[serde(default, skip_serializing_if = "is_false")]
    pub streaming: bool,
    /// Who sent a message when the user didn't type it here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<SenderInfo>,
    /// The turn it belongs to, when the host recorded it: items of one turn
    /// group together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<ToolMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_end: Option<TurnEndMeta>,
    /// A new thread can fork from here ([`crate::ThreadOp::Fork`]'s `at`).
    /// False from an older host.
    #[serde(default, skip_serializing_if = "is_false")]
    pub forkable: bool,
    /// What the host keeps with a message for whoever draws it (a plugin's
    /// `send-options.meta`, the app's `hal.*` keys): the same keys and
    /// values its own `item-meta` reads. Empty from an older host.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    #[default]
    Done,
    /// A tool still running, a reply still streaming.
    Running,
    /// A permission prompt or question waits on the user.
    Waiting,
    /// A tool that failed or was denied, a turn that ended in an error, an
    /// error notice.
    Failed,
    /// One this peer doesn't know yet: show it as done.
    #[serde(other)]
    Unknown,
}

/// Who sent a message the user didn't type here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SenderInfo {
    /// What to call it: a thread's title, a plugin's name, a session's
    /// name, a phone's name.
    pub name: String,
    /// What it is: `thread:<id>` (a thread of the same host: a link to it),
    /// `plugin:<id>`, `session:<name>` or `mobile:<device id>`.
    pub reference: String,
}

/// More about a tool call.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolMeta {
    /// The agent's id for the call.
    pub id: String,
    /// The whole input's size as JSON, in bytes: more than
    /// [`crate::Tool::input`] holds when it was cut short.
    pub input_bytes: u64,
    /// The whole output's size, in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_bytes: Option<u64>,
    /// How many steps its subagent took ([`DetailPart::SubSteps`]).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub sub_steps: u32,
    /// The last of them, as a line ("Read src/main.rs").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_step: Option<String>,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// More about a turn's end.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnEndMeta {
    /// What the agent said it ended with (an error's text, say).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
}

/// Which detail of an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetailPart {
    /// A tool's whole input, as JSON.
    ToolInput,
    /// A tool's whole output.
    ToolOutput,
    /// A subagent's steps, as a JSON list of [`SubStep`]s.
    SubSteps,
    /// One this peer doesn't know (from a newer one): the host refuses it.
    #[serde(other)]
    Unknown,
}

/// See [`crate::Request::ItemDetail`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetailRequest {
    pub thread: String,
    /// The item's [`crate::Item::id`].
    pub item: u64,
    pub rev: u64,
    pub part: DetailPart,
    /// Where to start, in bytes (a character boundary the last chunk ended
    /// on).
    #[serde(default)]
    pub offset: u64,
}

/// A chunk of an item's detail.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetailChunk {
    pub item: u64,
    pub rev: u64,
    pub part: DetailPart,
    pub offset: u64,
    /// At most [`DETAIL_CHUNK`] bytes, cut on a character boundary.
    pub text: String,
    /// The whole detail's size, in bytes (at most [`MAX_DETAIL`]).
    pub total: u64,
    /// The detail was longer than [`MAX_DETAIL`] and ends there.
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
}

impl DetailChunk {
    /// Whether this is the last chunk.
    pub fn done(&self) -> bool {
        self.offset + self.text.len() as u64 >= self.total
    }
}

/// A step of a subagent's work ([`DetailPart::SubSteps`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum SubStep {
    Text {
        text: String,
    },
    Tool {
        id: String,
        name: String,
        summary: String,
        status: SubStepStatus,
    },
    /// One this peer doesn't know yet: skip it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubStepStatus {
    Running,
    Done,
    Failed,
    #[serde(other)]
    Unknown,
}

/// `text` made into one line of at most [`PREVIEW_LIMIT`] bytes: runs of
/// whitespace (newlines included) become one space, and a cut ends in `…`.
pub fn preview(text: &str) -> String {
    let mut out = String::new();
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
        if out.len() > PREVIEW_LIMIT {
            break;
        }
    }
    if out.len() <= PREVIEW_LIMIT {
        return out;
    }
    let mut end = PREVIEW_LIMIT - '…'.len_utf8();
    while !out.is_char_boundary(end) {
        end -= 1;
    }
    out.truncate(end);
    out.push('…');
    out
}
