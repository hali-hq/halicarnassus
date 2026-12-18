//! What the computers this app is a client of share, as it keeps it: in
//! memory only, never on disk. Pure state, so it can be tested; `mod.rs`
//! feeds it each link's changes and carries out the subscriptions it asks
//! for.
//!
//! - **Servers** come from the computers' list ([`Mirror::set_servers`]):
//!   only paired ones, under their own ids. Forgetting one drops all it
//!   shared.
//! - **Projects and threads** are each server's last lists. They stay while
//!   it's offline (greyed by whoever draws them). `synced` says a project
//!   list came on the current connection: until it does after launch,
//!   nothing about a thread is known ([`Presence::PendingSync`]).
//! - **Transcripts** stay live for visible views and tabs the layout keeps
//!   off screen. Both count as showing the thread here. Views are counted
//!   ([`Mirror::set_consumers`]): the first view subscribes, a second one
//!   doesn't open it again (which would reset it), and the last one going
//!   unsubscribes without discarding it. What no view shows stays as a
//!   read cache until [`CACHE_BYTES`] is reached, least recently shown
//!   first out. One a view shows is never evicted: its size is bounded by
//!   the client already ([`hal_remote_client::MAX_HELD_ITEMS`]).

use std::{
    collections::{BTreeMap, HashMap, HashSet, hash_map::Entry},
    sync::Arc,
};

use hal_remote_client::{Changes, Connection, DetailState, DetailUpdate, RawPatch};
use hal_remote_proto as proto;

use super::ids::{Remote, qualify};

/// The most all transcripts no view shows may hold together (bytes, by
/// [`item_bytes`]). Past it, the least recently shown go.
pub const CACHE_BYTES: usize = 32 * 1024 * 1024;

/// Where a server stands, as plugins see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerState {
    Connected,
    /// Connecting, or reading its key at launch.
    Connecting,
    Offline,
    /// Needs pairing again (its key is missing).
    Unpaired,
}

/// A paired server as the computers' list has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerInfo {
    pub id: String,
    pub name: String,
    pub initials: Option<String>,
    pub state: ServerState,
    /// This machine's own device id on this server, once loaded or paired.
    pub device_id: Option<String>,
}

/// Whether a thread is there, as far as the app knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    Present,
    /// Confirmed gone: its server's list, received on this connection,
    /// doesn't have it.
    Removed,
    /// Its server is offline (or needs pairing again): unknown till it's back.
    Offline,
    /// Its server is connecting and hasn't sent its list yet.
    PendingSync,
    /// Its server isn't paired (any more).
    Forgotten,
}

/// A subscription to start or stop on a server's link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sub {
    Open { server: String, thread: String },
    Close { server: String, thread: String },
}

/// What applying a link's changes changed, for telling plugins.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// The server's projects (or its state): every list of it.
    pub list: bool,
    /// Threads whose summaries changed, qualified.
    pub threads: Vec<String>,
    /// Threads whose transcripts changed, qualified, with their item count.
    pub items: Vec<(String, u64)>,
    /// Threads that went, qualified, with their summaries as last heard:
    /// who they reported to is gone from the mirror with them.
    pub removed: Vec<(String, proto::ThreadSummary)>,
}

/// One server's lists.
#[derive(Debug)]
pub struct Server {
    pub info: ServerInfo,
    /// Its project list came on this connection.
    pub synced: bool,
    pub projects: Vec<proto::Project>,
    pub threads: HashMap<String, proto::ThreadSummary>,
    /// What it granted when it last connected: kept while it's away, which
    /// doesn't make it an older one.
    pub features: Vec<proto::Feature>,
}

impl Server {
    /// Whether it granted `feature` when it last connected.
    pub fn grants(&self, feature: proto::Feature) -> bool {
        self.features.contains(&feature)
    }

    /// Whether its last lists have `thread`: in a project's list, or as a
    /// summary that came after them.
    fn lists(&self, thread: &str) -> bool {
        self.threads.contains_key(thread)
            || self.projects.iter().any(|p| p.threads.iter().any(|t| t == thread))
    }
}

/// A thread's transcript, as held.
#[derive(Debug, Default)]
pub struct Held {
    /// Items before the first one held that its server still has.
    pub earlier: u64,
    items: Vec<Arc<proto::Item>>,
    /// Each item's revision for plugins (changes when the item does).
    revs: Vec<u64>,
    /// Where each item is in `items`, by id: rows are read one at a time
    /// while a transcript draws.
    places: HashMap<u64, usize>,
    /// Its first reply came (since it was last subscribed to).
    pub loaded: bool,
    pub loading_earlier: bool,
    pub error: Option<String>,
    /// Items the user expanded here (a tool's output, thinking): this
    /// app's own, never sent.
    expanded: HashSet<u64>,
    /// What expanding items fetched of them, by item and part, for the
    /// item's revision ([`proto::ItemMeta::rev`]) it was asked at.
    details: HashMap<(u64, proto::DetailPart), Detail>,
    /// Views showing it.
    consumers: u32,
    /// Running sum of [`item_bytes`] across `items`, kept up incrementally.
    item_bytes_total: usize,
    /// What it holds, by [`item_bytes`] plus fetched details.
    bytes: usize,
    /// When a view last stopped showing it, for eviction.
    shown_at: u64,
}

/// The rest of an item, fetched when it was expanded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Detail {
    /// The item's revision it's for.
    pub rev: u64,
    pub state: DetailState,
    /// A subagent's steps ([`proto::DetailPart::SubSteps`]), parsed once
    /// when they came rather than on every read.
    pub steps: Vec<proto::SubStep>,
}

impl Detail {
    fn new(rev: u64, state: DetailState) -> Self {
        Detail { rev, state, steps: Vec::new() }
    }
}

impl Held {
    /// The rest of `item`'s `part`, if it came for the item as it is now.
    pub fn detail(&self, item: &proto::Item, part: proto::DetailPart) -> Option<&str> {
        let rev = item.meta.as_ref()?.rev;
        match self.details.get(&(item.id, part))? {
            Detail { rev: at, state: DetailState::Ready { text, .. }, .. } if *at == rev => {
                Some(text)
            }
            _ => None,
        }
    }

    /// A subagent's steps of `item`, if they came for the item as it is now.
    pub fn sub_steps(&self, item: &proto::Item) -> Option<&[proto::SubStep]> {
        let rev = item.meta.as_ref()?.rev;
        let detail = self.details.get(&(item.id, proto::DetailPart::SubSteps))?;
        let ready = matches!(detail.state, DetailState::Ready { .. });
        (detail.rev == rev && ready).then_some(detail.steps.as_slice())
    }

    /// How fetching the rest of item `item` stands: (loading, error,
    /// truncated); none if nothing was asked.
    pub fn detail_state(&self, item: u64) -> Option<(bool, Option<String>, bool)> {
        let mut found = None;
        for ((id, _), detail) in &self.details {
            if *id != item {
                continue;
            }
            let (loading, error, truncated) = found.get_or_insert((false, None, false));
            match &detail.state {
                DetailState::Loading => *loading = true,
                DetailState::Failed(why) => *error = Some(why.clone()),
                DetailState::Ready { truncated: cut, .. } => *truncated |= *cut,
                DetailState::Outdated => {}
            }
        }
        found
    }

    fn detail_bytes(&self) -> usize {
        self.details
            .values()
            .map(|d| match &d.state {
                DetailState::Ready { text, .. } => text.len(),
                DetailState::Failed(why) => why.len(),
                DetailState::Loading | DetailState::Outdated => 0,
            })
            .sum()
    }

    /// (item id, revision), oldest first.
    #[cfg(test)]
    pub fn keys(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.entries().map(|(item, rev)| (item.id, rev))
    }

    /// Each item with its revision, oldest first.
    pub fn entries(&self) -> impl Iterator<Item = (&proto::Item, u64)> + '_ {
        self.items.iter().map(Arc::as_ref).zip(self.revs.iter().copied())
    }

    pub fn item(&self, id: u64) -> Option<&proto::Item> {
        self.items.get(*self.places.get(&id)?).map(Arc::as_ref)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn expanded(&self, id: u64) -> bool {
        self.expanded.contains(&id)
    }

    /// A view shows it, so it's followed.
    pub fn live(&self) -> bool {
        self.consumers > 0
    }

    /// Apply a patch (see [`RawPatch`]'s docs). Whether anything changed.
    fn apply(&mut self, patch: RawPatch, next_rev: &mut u64) -> bool {
        let flags = (patch.loaded, patch.loading_earlier, patch.error.clone());
        let changed_flags = flags != (self.loaded, self.loading_earlier, self.error.clone());
        (self.loaded, self.loading_earlier, self.error) = flags;
        if patch.reset && !patch.loaded && patch.items.is_empty() && !self.items.is_empty() {
            // Opened again (shown again, or the connection came back):
            // what's held stays readable until the reply replaces it.
            return changed_flags;
        }
        let mut bump = || {
            *next_rev += 1;
            *next_rev
        };
        let mut changed = changed_flags;
        if patch.reset {
            // Items that didn't change keep their revisions, so rows drawn
            // already aren't drawn again (scrolling back resets the list).
            let old: HashMap<u64, (&Arc<proto::Item>, u64)> = self
                .items
                .iter()
                .zip(&self.revs)
                .map(|(item, rev)| (item.id, (item, *rev)))
                .collect();
            let revs: Vec<u64> = patch
                .items
                .iter()
                .map(|item| match old.get(&item.id) {
                    Some((held, rev)) if Arc::ptr_eq(held, item) || same(held, item) => *rev,
                    _ => bump(),
                })
                .collect();
            self.items = patch.items;
            self.revs = revs;
            self.earlier = patch.earlier;
            changed = true;
            self.places = self.items.iter().enumerate().map(|(i, item)| (item.id, i)).collect();
            self.expanded.retain(|id| self.places.contains_key(id));
            self.details.retain(|(id, _), _| self.places.contains_key(id));
            self.item_bytes_total = self.items.iter().map(|item| item_bytes(item)).sum();
            self.bytes = self.item_bytes_total + self.detail_bytes();
        } else {
            let mut removed_ids = false;
            for item in patch.items {
                let Some(place) = item.ix.checked_sub(self.earlier) else { continue };
                let place = usize::try_from(place).unwrap_or(usize::MAX);
                if place < self.items.len() {
                    let old_bytes = item_bytes(&self.items[place]);
                    let new_bytes = item_bytes(&item);
                    let old_id = self.items[place].id;
                    let new_id = item.id;
                    if old_id != new_id {
                        if let Entry::Occupied(entry) = self.places.entry(old_id)
                            && *entry.get() == place
                        {
                            entry.remove();
                        }
                        self.places.insert(new_id, place);
                        removed_ids = true;
                    }
                    self.items[place] = item;
                    self.revs[place] = bump();
                    self.item_bytes_total =
                        self.item_bytes_total.saturating_sub(old_bytes) + new_bytes;
                } else if place == self.items.len() {
                    let new_bytes = item_bytes(&item);
                    self.places.insert(item.id, place);
                    self.items.push(item);
                    self.revs.push(bump());
                    self.item_bytes_total += new_bytes;
                } else {
                    // A gap: the client resets the list when it has the rest.
                    continue;
                }
                changed = true;
            }
            let keep =
                usize::try_from(patch.len.saturating_sub(self.earlier)).unwrap_or(usize::MAX);
            if self.items.len() > keep {
                for (offset, removed) in self.items.drain(keep..).enumerate() {
                    let idx = keep + offset;
                    self.item_bytes_total =
                        self.item_bytes_total.saturating_sub(item_bytes(&removed));
                    if let Entry::Occupied(entry) = self.places.entry(removed.id)
                        && *entry.get() == idx
                    {
                        entry.remove();
                    }
                }
                self.revs.truncate(keep);
                removed_ids = true;
                changed = true;
            }
            if removed_ids {
                self.expanded.retain(|id| self.places.contains_key(id));
                self.details.retain(|(id, _), _| self.places.contains_key(id));
            }
            self.bytes = self.item_bytes_total + self.detail_bytes();
            debug_assert_eq!(
                self.item_bytes_total,
                self.items.iter().map(|item| item_bytes(item)).sum::<usize>()
            );
            debug_assert_eq!(
                self.places,
                self.items.iter().enumerate().map(|(i, item)| (item.id, i)).collect()
            );
        }
        changed
    }
}

/// The same item, wherever it is (`ix` aside).
fn same(a: &proto::Item, b: &proto::Item) -> bool {
    a.id == b.id && a.at == b.at && a.kind == b.kind && a.meta == b.meta
}

/// About what holding `item` costs: its texts, which the server chooses the
/// length of.
pub fn item_bytes(item: &proto::Item) -> usize {
    use proto::ItemKind as K;
    let images = |images: &[proto::ImageRef]| images.iter().map(|i| i.0.len()).sum::<usize>();
    let kind = match &item.kind {
        K::User { text, images: imgs, sender, .. } => {
            text.len() + images(imgs) + sender.as_ref().map_or(0, String::len)
        }
        K::Assistant { text, images: linked, .. } => {
            text.len() + linked.iter().map(|l| l.target.len() + l.image.0.len()).sum::<usize>()
        }
        K::Thinking { text, .. } => text.len(),
        K::Tool(tool) => {
            let questions: usize = tool
                .questions
                .iter()
                .map(|q| {
                    q.question.len()
                        + q.header.len()
                        + q.options
                            .iter()
                            .map(|o| o.label.len() + o.description.len())
                            .sum::<usize>()
                })
                .sum();
            let answers: usize =
                tool.answers.iter().map(|a| a.question.len() + a.answer.len()).sum();
            tool.name.len()
                + tool.summary.len()
                + tool.input.len()
                + tool.output.as_ref().map_or(0, |o| o.text.len())
                + questions
                + answers
                + images(&tool.images)
        }
        K::TurnEnd { subtype, .. } => subtype.len(),
        K::Notice { text, .. } => text.len(),
        K::Unknown => 0,
    };
    let meta = item.meta.as_ref().map_or(0, |m| {
        m.label.len()
            + m.preview.len()
            + m.turn.as_ref().map_or(0, String::len)
            + m.sender.as_ref().map_or(0, |s| s.name.len() + s.reference.len())
            + m.tool
                .as_ref()
                .map_or(0, |t| t.id.len() + t.last_step.as_ref().map_or(0, String::len))
            + m.turn_end.as_ref().map_or(0, |e| e.message.as_ref().map_or(0, String::len))
            + m.tags.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>()
    });
    // What every item costs besides its texts.
    const OVERHEAD: usize = 96;
    kind + meta + OVERHEAD
}

/// What the paired servers share.
#[derive(Debug)]
pub struct Mirror {
    /// In the computers' list's order.
    servers: Vec<Server>,
    /// By (server, thread id).
    transcripts: HashMap<(String, String), Held>,
    next_rev: u64,
    /// Counts views coming and going, for eviction's order.
    clock: u64,
    /// See [`CACHE_BYTES`].
    cache_bytes: usize,
}

impl Default for Mirror {
    fn default() -> Self {
        Mirror::with_cache(CACHE_BYTES)
    }
}

impl Mirror {
    pub fn with_cache(cache_bytes: usize) -> Self {
        Mirror {
            servers: Vec::new(),
            transcripts: HashMap::new(),
            next_rev: 0,
            clock: 0,
            cache_bytes,
        }
    }

    pub fn servers(&self) -> &[Server] {
        &self.servers
    }

    pub fn server(&self, id: &str) -> Option<&Server> {
        self.servers.iter().find(|s| s.info.id == id)
    }

    /// Server `id`'s name as the user sees it: with the end of its id when
    /// another paired computer has the same name ([`display_name`]).
    pub fn display_name(&self, id: &str) -> Option<String> {
        self.server(id)?;
        display_name(self.servers.iter().map(|s| (s.info.id.as_str(), s.info.name.as_str())), id)
    }

    fn server_mut(&mut self, id: &str) -> Option<&mut Server> {
        self.servers.iter_mut().find(|s| s.info.id == id)
    }

    /// The paired servers now. Ones gone (forgotten) take all they shared
    /// with them; one going offline keeps its lists, and needs a new list
    /// before what it says counts again. Whether any changed.
    pub fn set_servers(&mut self, list: Vec<ServerInfo>) -> bool {
        let mut changed = list.len() != self.servers.len();
        let mut old: Vec<Server> = std::mem::take(&mut self.servers);
        for info in list {
            let server = match old.iter().position(|s| s.info.id == info.id) {
                Some(i) => {
                    let mut server = old.swap_remove(i);
                    if server.info != info {
                        changed = true;
                        if info.state != ServerState::Connected {
                            server.synced = false;
                        }
                        server.info = info;
                    }
                    server
                }
                None => {
                    changed = true;
                    Server {
                        info,
                        synced: false,
                        projects: Vec::new(),
                        threads: HashMap::new(),
                        features: Vec::new(),
                    }
                }
            };
            self.servers.push(server);
        }
        for gone in old {
            self.transcripts.retain(|(server, _), _| *server != gone.info.id);
        }
        changed
    }

    /// A new link (a new key) for `server`: what it says counts from its
    /// next list on.
    pub fn relinked(&mut self, server: &str) {
        if let Some(server) = self.server_mut(server) {
            server.synced = false;
        }
    }

    /// Take a link's changes. Changes from a server that isn't paired (a
    /// pairing under way) are dropped.
    pub fn apply(&mut self, server_id: &str, changes: Changes) -> Applied {
        let mut applied = Applied::default();
        let Some(server) = self.servers.iter_mut().find(|s| s.info.id == server_id) else {
            return applied;
        };
        if let Some(connection) = &changes.connection
            && !matches!(connection, Connection::Connected { .. })
        {
            server.synced = false;
        }
        if let Some(granted) = changes.granted {
            server.features = granted;
        }
        if let Some(projects) = changes.projects {
            server.projects = projects;
            server.synced = true;
            applied.list = true;
        }
        // What the link says wins: its list may be the last connection's.
        if let Some(synced) = changes.synced
            && synced != server.synced
        {
            server.synced = synced;
            applied.list = true;
        }
        for summary in changes.threads {
            applied.threads.push(qualify(server_id, &summary.id));
            server.threads.insert(summary.id.clone(), summary);
        }
        for gone in changes.removed_threads {
            if let Some(summary) = server.threads.remove(&gone) {
                applied.removed.push((qualify(server_id, &gone), summary));
            }
            // The server may say so without a new project list.
            for project in &mut server.projects {
                project.threads.retain(|t| *t != gone);
            }
            applied.threads.push(qualify(server_id, &gone));
            let key = (server_id.to_owned(), gone);
            if let Some(held) = self.transcripts.remove(&key)
                && held.live()
            {
                // Its view still shows it (until the layout repairs it).
                self.transcripts.insert(key, held);
            }
        }
        for patch in changes.transcripts {
            let key = (server_id.to_owned(), patch.thread.clone());
            // Only what a view asked for: a patch for a thread no view
            // shows (one closed meanwhile) is dropped unless it's held.
            let Some(held) = self.transcripts.get_mut(&key) else { continue };
            if held.apply(patch, &mut self.next_rev) {
                applied.items.push((qualify(server_id, &key.1), held.len() as u64));
            }
        }
        self.evict();
        applied
    }

    /// Whether `thread` is there.
    pub fn presence(&self, thread: Remote) -> Presence {
        let Some(server) = self.server(thread.server) else { return Presence::Forgotten };
        match server.info.state {
            ServerState::Offline | ServerState::Unpaired => Presence::Offline,
            ServerState::Connected | ServerState::Connecting if !server.synced => {
                Presence::PendingSync
            }
            ServerState::Connected | ServerState::Connecting => {
                if server.lists(thread.id) {
                    Presence::Present
                } else {
                    Presence::Removed
                }
            }
        }
    }

    pub fn summary(&self, thread: Remote) -> Option<&proto::ThreadSummary> {
        self.server(thread.server)?.threads.get(thread.id)
    }

    pub fn transcript(&self, thread: Remote) -> Option<&Held> {
        self.transcripts.get(&(thread.server.to_owned(), thread.id.to_owned()))
    }

    /// Parts `parts` of item `item` of `thread` are to be fetched: whether
    /// any isn't already, for the item as it is now (failed ones are asked
    /// again).
    pub fn detail_asked(&mut self, thread: Remote, item: u64, parts: &[proto::DetailPart]) -> bool {
        let key = (thread.server.to_owned(), thread.id.to_owned());
        let Some(held) = self.transcripts.get_mut(&key) else { return false };
        let Some(rev) = held.item(item).and_then(|i| i.meta.as_ref()).map(|m| m.rev) else {
            return false;
        };
        let mut new = false;
        for part in parts {
            let detail = held
                .details
                .entry((item, *part))
                .or_insert_with(|| Detail::new(0, DetailState::Outdated));
            let asked = detail.rev == rev
                && !matches!(detail.state, DetailState::Failed(_) | DetailState::Outdated);
            if !asked {
                *detail = Detail::new(rev, DetailState::Loading);
                new = true;
            }
        }
        new
    }

    /// A detail of `server`'s came, failed or went out of date: the item's
    /// count of its thread if it's held (its row draws again).
    pub fn detail(&mut self, server: &str, update: DetailUpdate) -> Option<u64> {
        let key = (server.to_owned(), update.key.thread.clone());
        let held = self.transcripts.get_mut(&key)?;
        let place = *held.places.get(&update.key.item)?;
        let rev = held.items[place].meta.as_ref().map_or(0, |m| m.rev);
        // A refusal says rev 0: it's for the item as it is.
        let rev = if update.rev == 0 { rev } else { update.rev };
        let mut detail = Detail::new(rev, update.state);
        if let (proto::DetailPart::SubSteps, DetailState::Ready { text, truncated }) =
            (update.key.part, &detail.state)
        {
            detail.steps = serde_json::from_str(text).unwrap_or_default();
            // Held once, parsed: the text isn't read again.
            detail.state = DetailState::Ready { text: String::new(), truncated: *truncated };
        }
        held.details.insert((update.key.item, update.key.part), detail);
        held.bytes = held.item_bytes_total + held.detail_bytes();
        self.next_rev += 1;
        held.revs[place] = self.next_rev;
        let len = held.len() as u64;
        self.evict();
        Some(len)
    }

    /// Expand an item, or fold it again. Whether the item is held.
    pub fn toggle_expanded(&mut self, thread: Remote, item: u64) -> bool {
        let key = (thread.server.to_owned(), thread.id.to_owned());
        let Some(held) = self.transcripts.get_mut(&key) else { return false };
        let Some(&place) = held.places.get(&item) else { return false };
        if !held.expanded.remove(&item) {
            held.expanded.insert(item);
        }
        self.next_rev += 1;
        held.revs[place] = self.next_rev;
        true
    }

    /// How many views show each remote thread now: subscribe to the ones
    /// that weren't shown, unsubscribe from the ones no longer shown. A
    /// thread of a server that isn't paired is left out.
    pub fn set_consumers(&mut self, shown: &BTreeMap<(String, String), u32>) -> Vec<Sub> {
        let mut subs = Vec::new();
        self.clock += 1;
        for ((server, thread), held) in &mut self.transcripts {
            let now = shown.get(&(server.clone(), thread.clone())).copied().unwrap_or(0);
            if held.consumers > 0 && now == 0 {
                held.shown_at = self.clock;
                held.loading_earlier = false;
                subs.push(Sub::Close { server: server.clone(), thread: thread.clone() });
            } else if held.consumers == 0 && now > 0 {
                subs.push(Sub::Open { server: server.clone(), thread: thread.clone() });
            }
            held.consumers = now;
        }
        for ((server, thread), &count) in shown {
            let key = (server.clone(), thread.clone());
            if count == 0 || self.transcripts.contains_key(&key) || self.server(server).is_none() {
                continue;
            }
            self.transcripts.insert(key, Held { consumers: count, ..Held::default() });
            subs.push(Sub::Open { server: server.clone(), thread: thread.clone() });
        }
        subs.sort_by(|a, b| sub_key(a).cmp(&sub_key(b)));
        self.evict();
        subs
    }

    /// The threads of `server` a view shows: subscribed to again on a new
    /// link.
    pub fn live(&self, server: &str) -> Vec<String> {
        let mut live: Vec<String> = self
            .transcripts
            .iter()
            .filter(|((s, _), held)| s == server && held.live())
            .map(|((_, thread), _)| thread.clone())
            .collect();
        live.sort_unstable();
        live
    }

    /// What all held transcripts take (bytes).
    #[cfg(test)]
    pub fn held_bytes(&self) -> usize {
        self.transcripts.values().map(|held| held.bytes).sum()
    }

    /// Drop what no view shows, least recently shown first, down to the
    /// cache's size.
    fn evict(&mut self) {
        let cached_bytes: usize =
            self.transcripts.values().filter(|held| !held.live()).map(|held| held.bytes).sum();
        if cached_bytes <= self.cache_bytes {
            return;
        }
        let mut cached: Vec<(u64, usize, (String, String))> = self
            .transcripts
            .iter()
            .filter(|(_, held)| !held.live())
            .map(|(key, held)| (held.shown_at, held.bytes, key.clone()))
            .collect();
        let mut total: usize = cached.iter().map(|(_, bytes, _)| bytes).sum();
        if total <= self.cache_bytes {
            return;
        }
        cached.sort();
        for (_, bytes, key) in cached {
            if total <= self.cache_bytes {
                break;
            }
            self.transcripts.remove(&key);
            total -= bytes;
        }
    }
}

fn sub_key(sub: &Sub) -> (&str, &str, bool) {
    match sub {
        Sub::Open { server, thread } => (server, thread, true),
        Sub::Close { server, thread } => (server, thread, false),
    }
}

/// The fewest hex digits of a server id that tell look-alikes apart.
const SUFFIX_DIGITS: usize = 4;

/// Server `id`'s name among `servers` (id, name): with the end of its id,
/// "Ada's MacBook Pro (…3f9a)", when another has the same name (ignoring
/// case and spaces round it), growing a digit at a time until every label
/// is unique. The host's copy of the plugin SDK's
/// `remote::disambiguated`, which plugins name computers by: the two must
/// agree.
pub fn display_name<'a>(
    servers: impl IntoIterator<Item = (&'a str, &'a str)>,
    id: &str,
) -> Option<String> {
    let servers: Vec<(&str, &str)> = servers.into_iter().collect();
    let key = |name: &str| name.trim().to_lowercase();
    let shared = |name: &str| servers.iter().filter(|(_, n)| key(n) == key(name)).count() > 1;
    let label = |(sid, name): (&str, &str), digits: usize| {
        if !shared(name) {
            return name.to_owned();
        }
        let chars: Vec<char> = sid.chars().collect();
        let tail: String = chars[chars.len().saturating_sub(digits)..].iter().collect();
        format!("{} (…{tail})", name.trim())
    };
    let longest = servers.iter().map(|(sid, _)| sid.chars().count()).max().unwrap_or(0);
    let at = servers.iter().position(|(sid, _)| *sid == id)?;
    let mut digits = SUFFIX_DIGITS;
    loop {
        let mut keys: Vec<String> = servers.iter().map(|s| key(&label(*s, digits))).collect();
        keys.sort_unstable();
        keys.dedup();
        if keys.len() == servers.len() || digits >= longest {
            return Some(label(servers[at], digits));
        }
        digits += 1;
    }
}

#[cfg(test)]
#[path = "mirror_tests.rs"]
pub(crate) mod tests;
