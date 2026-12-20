//! Messages and new threads sent to other computers (stage 4 of
//! `docs/design/desktop-remote-client.md`): pure state, so it can be
//! tested; `actions.rs` carries out what it asks ([`Do`]) on the links and
//! brings their answers back.
//!
//! - **Ops.** Each message or new thread is one user action with a random
//!   op id. The server does an op at most once (it remembers its reply for
//!   ten minutes), so going again after a lost reply reuses the op.
//! - **Held sends** follow the client's contract
//!   ([`hal_remote_client::Session::call`]): one made while offline waits up
//!   to [`HOLD_MS`] from when it was made, cancellable only until it first
//!   goes out. One that went and lost its reply goes again with its op; past
//!   the limit it's [`State::Unconfirmed`] (it may have run), not failed.
//! - **Images** aren't held by the client, and the server drops what a
//!   device uploaded when its connection goes. So an op keeps its images'
//!   bytes in memory (bounded: [`MAX_IMAGE_BYTES`] each,
//!   [`MAX_HELD_BYTES`] in all) and uploads them only once connected, right
//!   before it's sent. Uploads that the server lost before the message
//!   went (a disconnect between upload and send) come back as the server's
//!   refusal: nothing ran, so it uploads again and goes with a new op, at
//!   most [`MAX_ROUNDS`] times. A disconnect between send and answer resends
//!   the same op, which the server answers without running it twice.
//! - **Order.** A server's ops go in the order they were made: one waiting
//!   for its images (to be read, to upload, or to be answered, since the
//!   server may have lost its uploads) holds back the ones after it.
//! - **New threads** start from a draft ([`Draft`]): a project on a server,
//!   a model and mode, until the first submit sends `NewThread` (which
//!   creates and sends in one go). The draft is bound to the thread the
//!   server started; until then a failed send leaves it as it was.
//! - **Saved:** only the drafts whose thread hasn't started, as the user
//!   set them up ([`SavedDraft`], in Settings), so a pane or composer that
//!   names one finds it again after a restart. Sends stay in memory.

use std::{collections::BTreeMap, sync::Arc};

use hal_remote_client::{Error, HOLD_MS, HeldOp, for_computer};
use hal_remote_proto::{self as proto, Request, Response};
use serde::{Deserialize, Serialize};

use super::ids::qualify;

/// The biggest image one message may carry (bytes). The app's own
/// attachments are smaller (they're made to fit the agent's API).
pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
/// The most image bytes all waiting sends may hold together.
pub const MAX_HELD_BYTES: usize = 64 * 1024 * 1024;
/// How many times an op uploads its images again after the server lost them.
pub const MAX_ROUNDS: u32 = 3;
/// The most failed or unconfirmed sends kept for the user to see.
const MAX_FINISHED: usize = 50;
/// The most drafts kept (the oldest that started their thread go first).
const MAX_DRAFTS: usize = 64;
/// The most drafts saved over a restart (the newest).
const MAX_SAVED_DRAFTS: usize = 16;
/// What every draft's id (after the server) starts with. Server thread ids
/// are UUIDs, so none looks like one.
const DRAFT: &str = "new-";

/// An image waiting to be sent, in memory.
#[derive(Clone, Debug)]
pub struct Image {
    pub name: String,
    pub media_type: String,
    pub bytes: Arc<[u8]>,
    /// The composer's handle for it (`outgoing`), if it came from there:
    /// a failed send that's put back to edit holds it there again.
    pub handle: Option<String>,
}

/// Where a send stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Not handed to the link yet: its images are being read, or it waits
    /// for the connection to upload them, or for an earlier one.
    Waiting,
    /// Its images are going up.
    Uploading,
    /// With the link, not gone out yet (offline): it goes on reconnect.
    Held,
    /// Gone out at least once, no answer yet: it can't be taken back, and
    /// goes again with its op after a reconnect.
    Sent,
    /// Never admitted: it didn't run. `error` says why.
    Failed,
    /// It went, but no answer came before the hold ran out: it may or may
    /// not have run.
    Unconfirmed,
}

impl State {
    /// Still on its way (not failed or unconfirmed).
    pub fn active(self) -> bool {
        matches!(self, State::Waiting | State::Uploading | State::Held | State::Sent)
    }
}

/// What a send is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    /// A message to thread `thread` (the server's id). `queue`: held until
    /// the running turn ends.
    Message { thread: String, queue: bool },
    /// A draft's first message, which starts its thread; `new_worktree`:
    /// in a new git worktree (the draft's choice, taken when it was sent,
    /// so a later send makes its own); `role`: as this role of that
    /// computer's (the composer's Orchestrate). Both stay with it through
    /// a retry.
    NewThread { draft: String, new_worktree: bool, role: Option<String> },
}

#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about one send, each changing on its own: not one state"
)]
pub struct Send {
    /// Its id for the composer: its first op, kept when a retry takes a
    /// new one.
    pub id: String,
    pub op: String,
    pub server: String,
    pub what: What,
    pub text: String,
    pub images: Vec<Image>,
    /// How many images it was given (the bytes may still be being read).
    pub image_count: u32,
    /// Its images' bytes are being read off the disk.
    pub reading: bool,
    pub state: State,
    pub error: Option<String>,
    /// When it was made (unix ms): its hold counts from then.
    pub made_ms: u64,
    /// Uploads of this round, by image.
    uploads: Vec<Option<proto::Upload>>,
    /// The server answered this op with an error (and keeps that answer):
    /// going again takes a new op.
    spent: bool,
    /// Times the server lost its uploads before it ran (each takes a new
    /// op and uploads again), at most [`MAX_ROUNDS`].
    rounds: u32,
    /// Its upload failed with the connection: it waits for the next one
    /// ([`Sends::connected`]) rather than trying again at once.
    parked: bool,
    /// Counts the times it was handed out: an answer to an earlier time is
    /// stale.
    attempt: u64,
    /// Its op was handed to a link at least once: it may have reached the
    /// computer, whatever the link said since (that comes back later, in a
    /// drain). A new op starts again unhanded.
    handed: bool,
    /// Its op may have reached the computer on an attempt that went out
    /// (the link said it was sent, or it ended unconfirmed): going again
    /// with it, refused on the way, it stays unconfirmed rather than
    /// failed, so a new first message can't start the thread twice. A new
    /// op starts again unreached.
    reached: bool,
    /// When the attempt that first handed its op to a link was made (unix
    /// ms). A possibly delivered op goes again only within [`HOLD_MS`] of
    /// it, while the computer still remembers the op: a retry doesn't renew
    /// that. A new op starts without.
    first_ms: Option<u64>,
    /// Which pairing of its computer it belongs to ([`Sends::repaired`]).
    pairing: Pairing,
}

/// Which pairing of its computer a send belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pairing {
    /// The one there is now.
    Current,
    /// One since replaced, finished (failed or unconfirmed) when it was.
    Old,
    /// One since replaced, and stopped by that ([`Sends::repaired`]): it
    /// stays for the user to see until they act on it, never trimmed.
    Stopped,
}

impl Send {
    /// Going again would repeat, on another pairing, an op that may have
    /// reached the computer under an earlier one. That pairing may be
    /// another device, and the computer remembers ops per device, so it
    /// could run twice: refused.
    fn would_repeat_old_op(&self) -> bool {
        self.pairing != Pairing::Current && self.handed && !self.spent
    }

    /// Its op may have run, and the computer may have forgotten it by
    /// `now_ms` ([`HOLD_MS`] from its first send): going again could run
    /// it twice.
    fn too_late(&self, now_ms: u64) -> bool {
        self.reached
            && !self.spent
            && now_ms.saturating_sub(self.first_ms.unwrap_or(self.made_ms)) >= HOLD_MS
    }
}

impl Send {
    /// The qualified thread or draft it's for.
    pub fn target(&self) -> String {
        match &self.what {
            What::Message { thread, .. } => qualify(&self.server, thread),
            What::NewThread { draft, .. } => draft.clone(),
        }
    }

    fn bytes(&self) -> usize {
        self.images.iter().map(|i| i.bytes.len()).sum()
    }
}

/// A new thread on a server, before its first message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Draft {
    pub server: String,
    /// The project's folder there.
    pub project: String,
    pub model: Option<String>,
    /// The Claude account it starts on, picked with its model as one row
    /// ([`Draft::pick`]); none: the computer's default.
    pub account: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<proto::PermissionMode>,
    /// Start in a new git worktree of the project there, named after the
    /// thread's title (the composer's "New worktree").
    pub new_worktree: bool,
    /// The thread its first message started (the server's id), once the
    /// server said.
    pub thread: Option<String>,
    /// Whether the started thread has appeared in the server's listing yet.
    /// Once true, a later removal is reported as `Removed` rather than
    /// `PendingSync`.
    pub listed: bool,
    /// For dropping the oldest.
    made: u64,
}

impl Draft {
    /// The user picked `model` on `account` (a model menu's row): both are
    /// the draft's now. A model other than the one it starts on (`current`,
    /// the computer's default when it names none) takes its own efforts.
    pub fn pick(&mut self, model: String, account: Option<String>, current: Option<&str>) {
        if current != Some(model.as_str()) {
            self.effort = None;
        }
        self.model = Some(model);
        self.account = account;
    }
}

/// A draft whose thread hasn't started, as Settings keeps it: where it
/// starts and with what, all the user's own choices.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedDraft {
    /// Qualified (`remote:<server>:new-…`).
    pub id: String,
    pub server: String,
    pub project: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<proto::PermissionMode>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub new_worktree: bool,
}

/// Settings' saved drafts: one this build can't read is left out, not the
/// whole file.
pub fn lenient_drafts<'de, D>(deserializer: D) -> Result<Vec<SavedDraft>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    // Read whole first, as `store::lenient` does: a value of the wrong
    // shape is consumed, so the rest of the file still reads.
    let value = serde_json::Value::deserialize(deserializer)?;
    let entries: Vec<serde_json::Value> = serde_json::from_value(value).unwrap_or_default();
    Ok(entries.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect())
}

/// Whether a new thread's first message may go to its computer now: the
/// app's side of the gate the link keeps too
/// ([`hal_remote_client::Session::offers_project`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Offer {
    /// Connected, and the computer's list on this connection has the
    /// draft's project, exactly.
    Listed,
    /// Offline, or its list hasn't come on this connection yet: it waits.
    Wait,
    /// Its list on this connection hasn't the project: where it isn't, to
    /// show ("app isn't on Ada's MacBook Pro any more").
    Gone(String),
}

/// What [`Sends`] asks to be done on a link.
#[derive(Debug)]
pub enum Do {
    /// Upload image `index` of op `op`. `project`: for a new thread's first
    /// message, its draft's project (its path there), which the link checks
    /// against its project list right before the image goes; never sent.
    Upload {
        server: String,
        op: String,
        attempt: u64,
        index: usize,
        image: Image,
        project: Option<String>,
    },
    /// Send the op's request (held by the client while offline).
    Call { server: String, op: String, attempt: u64, request: Request, made_ms: u64 },
    /// Take back an op the client holds, if it hasn't gone out.
    Cancel { server: String, op: String },
}

/// What the user does to a send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Cancel,
    Retry,
    Dismiss,
}

/// A draft's thread started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bound {
    pub draft: String,
    /// The thread, qualified.
    pub thread: String,
}

/// Every send and draft.
#[derive(Debug, Default)]
pub struct Sends {
    /// Oldest first.
    sends: Vec<Send>,
    drafts: BTreeMap<String, Draft>,
    next_draft: u64,
}

/// A new random op id.
pub fn new_op() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Whether `id` (a remote id's part after the server) names a draft.
pub fn is_draft(id: &str) -> bool {
    id.starts_with(DRAFT)
}

impl Sends {
    // ---- Drafts ----

    /// A new draft for project `project` (its folder) of `server`: its
    /// qualified id.
    pub fn new_draft(&mut self, server: &str, project: &str) -> String {
        self.next_draft += 1;
        let id = qualify(server, &format!("{DRAFT}{}", new_op()));
        let draft = Draft {
            server: server.to_owned(),
            project: project.to_owned(),
            made: self.next_draft,
            ..Draft::default()
        };
        self.drafts.insert(id.clone(), draft);
        if self.drafts.len() > MAX_DRAFTS {
            self.drop_oldest_draft();
        }
        id
    }

    /// The oldest draft that has its thread (else the oldest without a
    /// send on its way) goes.
    fn drop_oldest_draft(&mut self) {
        let busy = |id: &str| self.sends.iter().any(|s| s.target() == id);
        let oldest = self
            .drafts
            .iter()
            .filter(|(id, _)| !busy(id))
            .min_by_key(|(_, d)| (d.thread.is_none(), d.made))
            .map(|(id, _)| id.clone());
        if let Some(id) = oldest {
            self.drafts.remove(&id);
        }
    }

    pub fn draft(&self, id: &str) -> Option<&Draft> {
        self.drafts.get(id)
    }

    /// The drafts to keep over a restart: those whose thread hasn't
    /// started, oldest first.
    pub fn saved_drafts(&self) -> Vec<SavedDraft> {
        let mut open: Vec<(&String, &Draft)> =
            self.drafts.iter().filter(|(_, d)| d.thread.is_none()).collect();
        open.sort_by_key(|(_, d)| d.made);
        let newest = open.len().saturating_sub(MAX_SAVED_DRAFTS);
        open.into_iter()
            .skip(newest)
            .map(|(id, d)| SavedDraft {
                id: id.clone(),
                server: d.server.clone(),
                project: d.project.clone(),
                model: d.model.clone(),
                account: d.account.clone(),
                effort: d.effort.clone(),
                mode: d.mode,
                new_worktree: d.new_worktree,
            })
            .collect()
    }

    /// Drafts kept from before ([`Sends::saved_drafts`]), oldest first. One
    /// whose computer isn't `paired` any more (forgotten meanwhile), or
    /// whose id isn't a draft of its computer, is left out.
    pub fn restore_drafts(&mut self, saved: Vec<SavedDraft>, paired: impl Fn(&str) -> bool) {
        for s in saved {
            let valid = super::ids::remote(&s.id)
                .is_some_and(|r| r.server == s.server && is_draft(r.id) && paired(r.server));
            let std::collections::btree_map::Entry::Vacant(slot) = self.drafts.entry(s.id) else {
                continue;
            };
            if !valid {
                continue;
            }
            self.next_draft += 1;
            slot.insert(Draft {
                server: s.server,
                project: s.project,
                model: s.model,
                account: s.account,
                effort: s.effort,
                mode: s.mode,
                new_worktree: s.new_worktree,
                made: self.next_draft,
                ..Draft::default()
            });
        }
        for _ in MAX_DRAFTS..self.drafts.len() {
            self.drop_oldest_draft();
        }
    }

    #[cfg(test)]
    pub fn draft_mut(&mut self, id: &str) -> Option<&mut Draft> {
        self.drafts.get_mut(id)
    }

    /// The folders of `server`'s drafts whose thread hasn't started.
    pub fn draft_folders(&self, server: &str) -> Vec<String> {
        let open = self.drafts.values().filter(|d| d.server == server && d.thread.is_none());
        open.map(|d| d.project.clone()).collect()
    }

    /// Draft `id`, while what it starts with can still change: its thread
    /// hasn't started and its first message isn't on its way (only a
    /// failed one is, which can be dismissed).
    pub fn editable_draft(&mut self, id: &str) -> Option<&mut Draft> {
        let sending = self.of(id).any(|s| s.state != State::Failed);
        self.drafts.get_mut(id).filter(|d| d.thread.is_none() && !sending)
    }

    /// Whether a draft on `server` started remote thread `thread` and `server`'s
    /// listing hasn't included it yet.
    pub fn has_unlisted_started(&self, server: &str, thread: &str) -> bool {
        self.drafts
            .values()
            .any(|d| !d.listed && d.server == server && d.thread.as_deref() == Some(thread))
    }

    /// Mark any started draft whose thread is now present in its server's
    /// listing, so a later removal isn't mistaken for the initial hand-off gap.
    pub fn note_listed(&mut self, is_listed: impl Fn(&str, &str) -> bool) {
        for draft in self.drafts.values_mut() {
            if !draft.listed
                && let Some(thread) = draft.thread.as_deref()
                && is_listed(&draft.server, thread)
            {
                draft.listed = true;
            }
        }
    }

    // ---- Sends ----

    /// The sends for qualified thread or draft `target`, oldest first.
    pub fn of(&self, target: &str) -> impl Iterator<Item = &Send> {
        self.sends.iter().filter(move |s| s.target() == target)
    }

    pub fn get(&self, op: &str) -> Option<&Send> {
        self.sends.iter().find(|s| s.op == op)
    }

    /// The op send `id` ([`Send::id`]) goes under now.
    pub fn op_of(&self, id: &str) -> Option<&str> {
        self.sends.iter().find(|s| s.id == id).map(|s| s.op.as_str())
    }

    fn get_mut(&mut self, op: &str) -> Option<&mut Send> {
        self.sends.iter_mut().find(|s| s.op == op)
    }

    /// Image bytes held by every send.
    pub fn held_bytes(&self) -> usize {
        self.sends.iter().map(Send::bytes).sum()
    }

    /// Make room for `bytes` more: failed and unconfirmed sends give their
    /// images up first, oldest first (retrying one then asks the user to attach them again).
    /// Whether it fits now.
    fn make_room(&mut self, bytes: usize) -> bool {
        for i in 0..self.sends.len() {
            if self.held_bytes() + bytes <= MAX_HELD_BYTES {
                break;
            }
            if !self.sends[i].state.active() {
                self.sends[i].images.clear();
            }
        }
        self.held_bytes() + bytes <= MAX_HELD_BYTES
    }

    /// A message for `target` (a qualified thread, or a draft) of `server`,
    /// made at `now_ms`, with `images` images whose bytes come with
    /// [`Sends::read`] (none: it has none). Its op.
    #[cfg(test)]
    pub fn add(
        &mut self,
        server: &str,
        target_id: &str,
        text: String,
        images: u32,
        queue: bool,
        now_ms: u64,
    ) -> Result<String, String> {
        self.add_as(server, target_id, text, images, queue, None, now_ms)
    }

    /// [`Sends::add`], a draft's first message starting its thread as
    /// `role` of that computer's, if given.
    #[expect(clippy::too_many_arguments, reason = "one message's parts, as the user sent it")]
    pub fn add_as(
        &mut self,
        server: &str,
        target_id: &str,
        text: String,
        images: u32,
        queue: bool,
        role: Option<String>,
        now_ms: u64,
    ) -> Result<String, String> {
        let qualified = qualify(server, target_id);
        let what = match self.drafts.get(&qualified) {
            // A draft whose thread started (its pane hasn't moved on yet):
            // a message to that thread.
            Some(Draft { thread: Some(thread), .. }) => {
                What::Message { thread: thread.clone(), queue }
            }
            Some(_) => {
                let first = self.of(&qualified).map(|s| s.state).find(|s| *s != State::Failed);
                match first {
                    Some(State::Unconfirmed) => {
                        return Err("The new thread may have started: retry its first message \
                                    (it won't start twice) or dismiss it."
                            .into());
                    }
                    Some(_) => {
                        return Err(
                            "The new thread is still starting: wait for it to start.".into()
                        );
                    }
                    None => {}
                }
                let new_worktree = self
                    .drafts
                    .get_mut(&qualified)
                    .is_some_and(|d| std::mem::take(&mut d.new_worktree));
                What::NewThread { draft: qualified, new_worktree, role }
            }
            None if is_draft(target_id) => {
                return Err("That new thread is gone: start another.".into());
            }
            None => What::Message { thread: target_id.to_owned(), queue },
        };
        let op = new_op();
        self.sends.push(Send {
            id: op.clone(),
            op: op.clone(),
            server: server.to_owned(),
            what,
            text,
            images: Vec::new(),
            image_count: images,
            reading: images > 0,
            state: State::Waiting,
            error: None,
            made_ms: now_ms,
            uploads: Vec::new(),
            spent: false,
            rounds: 0,
            parked: false,
            attempt: 0,
            handed: false,
            reached: false,
            first_ms: None,
            pairing: Pairing::Current,
        });
        Ok(op)
    }

    /// Op `op`'s images were read: `Ok` with their bytes, or why they
    /// couldn't be. Over [`MAX_IMAGE_BYTES`] each or [`MAX_HELD_BYTES`] in
    /// all, it fails.
    pub fn read(&mut self, op: &str, images: Result<Vec<Image>, String>) {
        let images = images.and_then(|images| {
            if images.iter().any(|i| i.bytes.len() > MAX_IMAGE_BYTES) {
                return Err("An image is too big to send to another computer.".into());
            }
            let bytes: usize = images.iter().map(|i| i.bytes.len()).sum();
            if !self.make_room(bytes) {
                return Err(
                    "Too many images are waiting to send: try again once they've gone.".into()
                );
            }
            Ok(images)
        });
        let Some(send) = self.get_mut(op) else { return };
        send.reading = false;
        match images {
            Ok(images) => {
                send.image_count = u32::try_from(images.len()).unwrap_or(u32::MAX);
                send.images = images;
            }
            Err(error) => stop(send, error),
        }
    }

    /// Hand out what can go now: per server in order, stopping at one that
    /// can't go yet (its images being read, or waiting for the connection
    /// to upload). `connected`: whether a server is connected now. `offer`:
    /// whether a new thread may start in a server's project now: until its
    /// list on this connection has it, a new thread's first message (and
    /// its images) waits; if that list hasn't it, it stops, never sent, its
    /// draft as it was.
    pub fn pump(
        &mut self,
        connected: impl Fn(&str) -> bool,
        offer: impl Fn(&str, &str) -> Offer,
    ) -> Vec<Do> {
        let mut out = Vec::new();
        let mut blocked: Vec<String> = Vec::new();
        for i in 0..self.sends.len() {
            let send = &self.sends[i];
            if blocked.contains(&send.server) {
                continue;
            }
            if send.state == State::Waiting
                && !send.reading
                && let Some(project) = self.new_thread_project(send)
            {
                match offer(&send.server, project) {
                    Offer::Listed => {}
                    Offer::Wait => {
                        blocked.push(send.server.clone());
                        continue;
                    }
                    Offer::Gone(why) => {
                        stop_gone(&mut self.sends[i], &why);
                        continue;
                    }
                }
            }
            let send = &self.sends[i];
            match send.state {
                State::Uploading => blocked.push(send.server.clone()),
                State::Waiting if send.reading => blocked.push(send.server.clone()),
                // With the link, its uploads may yet be lost (a disconnect
                // before it ran): it may have to go again, so what comes
                // after it waits until it's answered.
                State::Held | State::Sent if !send.images.is_empty() => {
                    blocked.push(send.server.clone());
                }
                State::Waiting if !send.images.is_empty() => {
                    if send.parked || !connected(&send.server) {
                        blocked.push(send.server.clone());
                        continue;
                    }
                    let send = &mut self.sends[i];
                    send.state = State::Uploading;
                    send.attempt += 1;
                    send.uploads = vec![None; send.images.len()];
                    let send = &self.sends[i];
                    let project = self.new_thread_project(send).map(str::to_owned);
                    for (index, image) in send.images.iter().enumerate() {
                        out.push(Do::Upload {
                            server: send.server.clone(),
                            op: send.op.clone(),
                            attempt: send.attempt,
                            index,
                            image: image.clone(),
                            project: project.clone(),
                        });
                    }
                    blocked.push(send.server.clone());
                }
                State::Waiting => {
                    let ok = match &send.what {
                        What::NewThread { draft, .. } => self.drafts.contains_key(draft),
                        What::Message { .. } => true,
                    };
                    if ok {
                        out.extend(self.call(i, Vec::new()));
                    } else {
                        let send = &mut self.sends[i];
                        fail(send, State::Failed, "That new thread is gone: start another.".into());
                    }
                }
                State::Held | State::Sent | State::Failed | State::Unconfirmed => {}
            }
        }
        out
    }

    /// The project (its path there) a new thread's first message starts in,
    /// if `send` is one and its draft is there.
    fn new_thread_project(&self, send: &Send) -> Option<&str> {
        match &send.what {
            What::NewThread { draft, .. } => self.drafts.get(draft).map(|d| d.project.as_str()),
            What::Message { .. } => None,
        }
    }

    /// Hand op `i` to its link with `uploads`.
    fn call(&mut self, i: usize, uploads: Vec<proto::Upload>) -> Option<Do> {
        let send = &self.sends[i];
        let request = match &send.what {
            What::Message { thread, queue } => Request::Send {
                mentions: Vec::new(),
                thread: thread.clone(),
                text: send.text.clone(),
                images: uploads,
                queue: *queue,
                op: Some(send.op.clone()),
            },
            What::NewThread { draft, new_worktree, role } => {
                let (new_worktree, role) = (*new_worktree, role.clone());
                let draft = self.drafts.get(draft)?;
                // The "No project" group isn't a folder: the computer makes
                // one for the chat.
                let projectless = draft.project == proto::PROJECTLESS_KEY;
                Request::NewThread(proto::NewThread {
                    cwd: if projectless { String::new() } else { draft.project.clone() },
                    projectless,
                    new_worktree: new_worktree && !projectless,
                    prompt: send.text.clone(),
                    images: uploads,
                    model: draft.model.clone(),
                    account: draft.account.clone(),
                    effort: draft.effort.clone(),
                    mode: draft.mode,
                    op: Some(send.op.clone()),
                    role,
                    ..proto::NewThread::default()
                })
            }
        };
        let send = &mut self.sends[i];
        send.state = State::Held;
        send.attempt += 1;
        send.handed = true;
        send.first_ms.get_or_insert(send.made_ms);
        Some(Do::Call {
            server: send.server.clone(),
            op: send.op.clone(),
            attempt: send.attempt,
            request,
            made_ms: send.made_ms,
        })
    }

    /// Image `index` of op `op` (its `attempt`) uploaded, or didn't. Once
    /// all are up, it's handed to its link.
    pub fn uploaded(
        &mut self,
        op: &str,
        attempt: u64,
        index: usize,
        result: Result<proto::Upload, Error>,
    ) -> Vec<Do> {
        let Some(i) = self.sends.iter().position(|s| s.op == op) else { return Vec::new() };
        let send = &mut self.sends[i];
        if send.attempt != attempt || send.state != State::Uploading {
            return Vec::new();
        }
        match result {
            Ok(upload) => {
                if let Some(slot) = send.uploads.get_mut(index) {
                    *slot = Some(upload);
                }
                if send.uploads.iter().all(Option::is_some) {
                    let uploads = send.uploads.drain(..).flatten().collect();
                    return self.call(i, uploads).into_iter().collect();
                }
            }
            // The connection went (or wasn't there yet): upload again
            // once the next one comes.
            Err(Error::Disconnected | Error::NotConnected) => {
                send.state = State::Waiting;
                send.parked = true;
                send.attempt += 1;
                send.uploads.clear();
            }
            Err(Error::ProjectGone) => stop_gone(send, PROJECT_GONE),
            // The server turned the image down, or answered something else:
            // this message wasn't sent (an earlier one with its op may have
            // been).
            Err(error) => stop(send, error.to_string()),
        }
        Vec::new()
    }

    /// Op `op` (its `attempt`) was refused by its link, unsent, because its
    /// computer's list on this connection hasn't its project
    /// ([`Error::ProjectGone`]): `why` says where it isn't. A refusal on
    /// this side, not the computer's answer, so its op isn't spent; one
    /// that may have reached the computer before stays unconfirmed.
    /// Whether it was this attempt's.
    pub fn gone(&mut self, op: &str, attempt: u64, why: &str) -> bool {
        let Some(send) = self.sends.iter_mut().find(|s| s.op == op) else { return false };
        if send.attempt != attempt || !send.state.active() {
            return false;
        }
        stop_gone(send, why);
        self.trim();
        true
    }

    /// Server `server` is connected (again): uploads that failed with the
    /// last connection go again.
    pub fn connected(&mut self, server: &str) {
        for send in self.sends.iter_mut().filter(|s| s.server == server) {
            send.parked = false;
        }
    }

    /// The link's ops not answered yet, for server `server`: which went out.
    /// Returns the distinct targets whose displayed state changed.
    pub fn held(&mut self, server: &str, held: &[HeldOp]) -> Vec<String> {
        let mut changed = Vec::new();
        for send in self.sends.iter_mut().filter(|s| s.server == server) {
            if let Some(h) = held.iter().find(|h| h.op == send.op)
                && matches!(send.state, State::Held | State::Sent)
            {
                let next = if h.sent { State::Sent } else { State::Held };
                send.reached |= h.sent;
                if send.state != next {
                    send.state = next;
                    let target = send.target();
                    if !changed.contains(&target) {
                        changed.push(target);
                    }
                }
            }
        }
        changed
    }

    /// Op `op` (its `attempt`) was answered. A draft whose thread started
    /// is bound to it.
    pub fn answered(
        &mut self,
        op: &str,
        attempt: u64,
        result: Result<Response, Error>,
    ) -> Option<Bound> {
        let i = self.sends.iter().position(|s| s.op == op)?;
        let send = &mut self.sends[i];
        if send.attempt != attempt {
            return None;
        }
        let error = match result {
            Ok(response) => {
                let send = self.sends.remove(i);
                let (What::NewThread { draft, .. }, Response::ThreadStarted { thread }) =
                    (send.what, response)
                else {
                    return None;
                };
                let qualified = qualify(&send.server, &thread);
                if let Some(d) = self.drafts.get_mut(&draft) {
                    d.thread = Some(thread);
                }
                return Some(Bound { draft, thread: qualified });
            }
            Err(error) => error,
        };
        match error {
            // Taken back before it went; one sent before stays unconfirmed.
            Error::Cancelled if send.reached => {
                fail(send, State::Unconfirmed, Error::Unconfirmed.to_string());
            }
            Error::Cancelled => {
                self.sends.remove(i);
            }
            Error::Unconfirmed => fail(send, State::Unconfirmed, Error::Unconfirmed.to_string()),
            Error::Host { reason }
                if reason == proto::UPLOAD_LOST
                    && !send.images.is_empty()
                    && send.rounds < MAX_ROUNDS =>
            {
                // The server lost the uploads before it ran it (and keeps
                // this answer for the op): up again, with a new op.
                send.op = new_op();
                send.handed = false;
                send.reached = false;
                send.first_ms = None;
                send.state = State::Waiting;
                send.rounds += 1;
                send.attempt += 1;
            }
            // The computer's own answer to the op: it didn't run, so it's
            // settled, and going again takes a new op.
            Error::Host { reason } => {
                send.spent = true;
                send.reached = false;
                let message = if reason == proto::UPLOAD_LOST {
                    for_computer(proto::UPLOAD_LOST_MESSAGE)
                } else {
                    reason
                };
                fail(send, State::Failed, message);
            }
            // Refused on this side, not answered: the op isn't spent.
            Error::ProjectGone => stop_gone(send, PROJECT_GONE),
            // The link gave up on it (the computer refused this device, or
            // was forgotten): if it went out, it may have run.
            Error::Disconnected if send.state == State::Sent => {
                fail(send, State::Unconfirmed, Error::Unconfirmed.to_string());
            }
            // Only this attempt failed: one sent before may still have run.
            other => stop(send, other.to_string()),
        }
        self.trim();
        None
    }

    /// Fail what has waited for its images to upload past [`HOLD_MS`] from
    /// when it was made (the link fails what it holds itself).
    pub fn expire(&mut self, now_ms: u64) -> bool {
        let mut changed = false;
        for send in &mut self.sends {
            if matches!(send.state, State::Waiting | State::Uploading)
                && now_ms.saturating_sub(send.made_ms) >= HOLD_MS
            {
                stop(send, Error::Expired.to_string());
                changed = true;
            }
        }
        self.trim();
        changed
    }

    /// When the next one waiting here (not with the link) runs out, if any.
    pub fn next_deadline(&self) -> Option<u64> {
        self.sends
            .iter()
            .filter(|s| matches!(s.state, State::Waiting | State::Uploading))
            .map(|s| s.made_ms.saturating_add(HOLD_MS))
            .min()
    }

    /// Whether `action` can be done to op `op` now, as [`Sends::cancel`],
    /// [`Sends::retry`] and [`Sends::dismiss`] would say: for a host call
    /// to answer before it's done.
    pub fn check(&self, op: &str, action: Action, now_ms: u64) -> Result<(), String> {
        let send = self.get(op).ok_or(GONE)?;
        match (action, send.state) {
            (Action::Cancel, State::Sent) => Err(Error::AlreadySent.to_string()),
            (Action::Retry | Action::Dismiss, state) if state.active() => {
                Err("It's still on its way.".into())
            }
            (Action::Retry, _) if send.would_repeat_old_op() => Err(REPAIRED_UNCONFIRMED.into()),
            (Action::Retry, _) if send.too_late(now_ms) => Err(TOO_LATE.into()),
            (Action::Cancel | Action::Retry | Action::Dismiss, _) => Ok(()),
        }
    }

    /// Take op `op` back. One with the link is asked back ([`Do::Cancel`]:
    /// its answer says whether it was); one that went out can't be.
    pub fn cancel(&mut self, op: &str) -> Result<Option<Do>, String> {
        let i = self.sends.iter().position(|s| s.op == op).ok_or(GONE)?;
        let send = &self.sends[i];
        match send.state {
            // A retry of an op that may have run, not gone again yet: back
            // to unconfirmed, so its draft can't start a second thread.
            State::Waiting | State::Uploading if send.reached => {
                let send = &mut self.sends[i];
                send.attempt += 1;
                fail(send, State::Unconfirmed, Error::Unconfirmed.to_string());
                Ok(None)
            }
            State::Waiting | State::Uploading | State::Failed | State::Unconfirmed => {
                self.sends.remove(i);
                Ok(None)
            }
            State::Held => {
                Ok(Some(Do::Cancel { server: send.server.clone(), op: send.op.clone() }))
            }
            State::Sent => Err(Error::AlreadySent.to_string()),
        }
    }

    /// Send a failed or unconfirmed op again, made now: with its op (the
    /// server answers a repeat with its first reply), unless the server
    /// already answered it with an error.
    pub fn retry(&mut self, op: &str, now_ms: u64) -> Result<(), String> {
        let send = self.get_mut(op).ok_or(GONE)?;
        if send.state.active() {
            return Err("It's still on its way.".into());
        }
        if send.would_repeat_old_op() {
            return Err(REPAIRED_UNCONFIRMED.into());
        }
        if send.too_late(now_ms) {
            return Err(TOO_LATE.into());
        }
        if send.reading
            || send.images.len() < usize::try_from(send.image_count).unwrap_or(usize::MAX)
        {
            return Err("Its images couldn't be read: attach them again.".into());
        }
        if send.spent {
            send.op = new_op();
            send.spent = false;
            send.handed = false;
            send.reached = false;
            send.first_ms = None;
        }
        send.state = State::Waiting;
        send.error = None;
        // One that may have run keeps its first send's deadline: the
        // computer forgets the op after that.
        send.made_ms = match send.first_ms {
            Some(first) if send.reached => first,
            _ => now_ms,
        };
        send.rounds = 0;
        send.parked = false;
        // Going on the pairing there is now, with an op it never had.
        send.pairing = Pairing::Current;
        send.attempt += 1;
        Ok(())
    }

    /// Forget a failed or unconfirmed op.
    pub fn dismiss(&mut self, op: &str) -> Result<(), String> {
        let i = self.sends.iter().position(|s| s.op == op).ok_or(GONE)?;
        if self.sends[i].state.active() {
            return Err("It's still on its way: cancel it instead.".into());
        }
        self.sends.remove(i);
        Ok(())
    }

    /// Server `server` (named `name`) was paired again: what was on its way
    /// under the old pairing stops rather than going on the new link, which
    /// may be another device under the same server id.
    ///
    /// - One whose op never went to a link (its images being read or
    ///   uploaded, or waiting for them) fails, with its text and images kept
    ///   to send again.
    /// - One whose op did (held, sent, or retried after it may have run)
    ///   may have reached the old computer, whatever was last heard: the
    ///   link says so in a drain the old link's end may never deliver. It's
    ///   unconfirmed and keeps its op.
    ///
    /// Neither, nor one that was already failed or unconfirmed with an op
    /// that went out, is ever sent again with that op ([`Sends::retry`]
    /// refuses it). Each stopped one's attempt moves on, so what the old
    /// link still answers is stale, and it's never trimmed. Returns the
    /// distinct targets whose state changed.
    pub fn repaired(&mut self, server: &str, name: &str) -> Vec<String> {
        let mut changed = Vec::new();
        for send in self.sends.iter_mut().filter(|s| s.server == server) {
            match send.state {
                State::Waiting | State::Uploading if !send.handed => {
                    fail(send, State::Failed, format!("{name} was paired again: not sent."));
                }
                State::Waiting | State::Uploading | State::Held | State::Sent => fail(
                    send,
                    State::Unconfirmed,
                    format!(
                        "{name} was paired again: it may have reached it before, so it isn't \
                         sent again."
                    ),
                ),
                State::Failed | State::Unconfirmed => {
                    if send.pairing == Pairing::Current {
                        send.pairing = Pairing::Old;
                    }
                    if !send.would_repeat_old_op() {
                        continue;
                    }
                    // Say why it won't go again now, not only once Retry is
                    // refused.
                    send.error = Some(format!(
                        "{name} was paired again: this may already have run there, so it isn't \
                         sent again."
                    ));
                    let target = send.target();
                    if !changed.contains(&target) {
                        changed.push(target);
                    }
                    continue;
                }
            }
            send.pairing = Pairing::Stopped;
            send.parked = false;
            send.attempt += 1;
            let target = send.target();
            if !changed.contains(&target) {
                changed.push(target);
            }
        }
        changed
    }

    /// Server `server` was forgotten: everything for it goes.
    pub fn forget_server(&mut self, server: &str) {
        self.sends.retain(|s| s.server != server);
        self.drafts.retain(|_, d| d.server != server);
    }

    /// The servers with sends.
    pub fn servers(&self) -> Vec<String> {
        let mut servers: Vec<String> = self.sends.iter().map(|s| s.server.clone()).collect();
        servers.sort_unstable();
        servers.dedup();
        servers
    }

    /// Keep at most [`MAX_FINISHED`] failed or unconfirmed, the newest,
    /// besides those a new pairing stopped (the user acts on each).
    fn trim(&mut self) {
        let trimmable = |s: &Send| !s.state.active() && s.pairing != Pairing::Stopped;
        let finished = self.sends.iter().filter(|s| trimmable(s)).count();
        let mut extra = finished.saturating_sub(MAX_FINISHED);
        self.sends.retain(|s| {
            if extra > 0 && trimmable(s) {
                extra -= 1;
                return false;
            }
            true
        });
    }
}

const GONE: &str = "That send is gone.";

/// Why one that may have run isn't sent again once its computer may have
/// forgotten it.
const TOO_LATE: &str = "It may already have run there, and it's too late to send it again \
                        safely: check that computer's threads, then dismiss it.";
/// Why a send whose op may have reached its computer under an earlier
/// pairing isn't sent again ([`Send::would_repeat_old_op`]).
const REPAIRED_UNCONFIRMED: &str = "It may have reached the computer before it was paired again, \
                                    so it isn't sent again: dismiss it, and send it anew if it \
                                    didn't run.";

/// Where a new thread's project isn't, when its computer's name isn't to
/// hand ([`Sends::gone`] gets it by name).
const PROJECT_GONE: &str = "Its project isn't on that computer any more";

/// Stop `send`, a new thread's first message whose project its computer
/// doesn't list (`why`: where it isn't). Never sent, it fails, its op kept
/// for a retry once the project is back; one whose op may have reached the
/// computer before stays unconfirmed, so it isn't taken for unsent.
fn stop_gone(send: &mut Send, why: &str) {
    if send.reached {
        let error = format!("{why}: it may have reached it before, so it isn't sent again.");
        fail(send, State::Unconfirmed, error);
    } else {
        fail(send, State::Failed, format!("{why}: it wasn't sent."));
    }
}

/// Stop `send` for a failure on this side, or of this attempt only: one
/// whose op may have reached the computer before stays unconfirmed (only
/// an answer to that op settles it), else it fails.
fn stop(send: &mut Send, error: String) {
    let state = if send.reached { State::Unconfirmed } else { State::Failed };
    fail(send, state, error);
}

fn fail(send: &mut Send, state: State, error: String) {
    send.reached |= state == State::Unconfirmed;
    send.state = state;
    send.error = Some(error);
    send.uploads.clear();
    // Kept: a retry sends them again. Bounded with every send's.
}

#[cfg(test)]
#[path = "sends_tests.rs"]
mod tests;
