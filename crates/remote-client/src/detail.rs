//! Item details fetched on demand ([`proto::Request::ItemDetail`]): a tool's
//! whole input or output, a subagent's steps. Each is fetched chunk by
//! chunk for one revision of its item, as one load: a chunk for an earlier
//! load (the item changed, or it was asked for again) is dropped.
//! Revisions mean something on one connection only (they start again when
//! the host does), so a new connection outdates everything held. What's held is
//! capped in bytes: past [`MAX_HELD_BYTES`], the details used longest ago
//! go, and the caller fetches them again if it needs them.

use std::collections::{BTreeMap, HashMap};

use hal_remote_proto::{self as proto, DetailChunk, DetailPart, DetailRequest};

/// The most detail text held, in bytes, across every thread on desktop.
pub const MAX_HELD_BYTES: usize = 32 * 1024 * 1024;
/// The most detail text held, in bytes, across every thread on a phone:
/// still fits a full [`proto::MAX_DETAIL`] (8 MiB) detail while capping
/// multi-detail retention 4× lower.
pub const PHONE_MAX_HELD_BYTES: usize = 8 * 1024 * 1024;

/// Which detail: of which item, of which open thread.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DetailKey {
    pub thread: String,
    pub item: u64,
    pub part: DetailPart,
}

/// Where a detail stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DetailState {
    Loading,
    Failed(String),
    /// All of it. `truncated`: the host serves only so much
    /// ([`proto::MAX_DETAIL`]), and this is where it stopped.
    Ready {
        text: String,
        truncated: bool,
    },
    /// The item changed since (or the detail was let go to save memory):
    /// ask again for it as it is now.
    Outdated,
}

/// A detail's new state ([`crate::Changes::details`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetailUpdate {
    pub key: DetailKey,
    /// The item's revision it's for.
    pub rev: u64,
    pub state: DetailState,
}

#[derive(Debug)]
struct Detail {
    rev: u64,
    /// Which load this is ([`Details::start`]): replies to earlier ones
    /// are dropped.
    load: u64,
    /// What came so far (all of it once ready).
    text: String,
    state: State,
    /// When it was last asked for, for letting the oldest go.
    used: u64,
}

#[derive(Debug, PartialEq)]
enum State {
    Loading,
    Ready { truncated: bool },
    Failed(String),
}

#[derive(Debug)]
pub(crate) struct Details {
    held: HashMap<DetailKey, Detail>,
    /// Bytes of text in `held`.
    bytes: usize,
    /// Cap in bytes before evicting the least-recently-used details.
    max_held_bytes: usize,
    /// A counter for [`Detail::used`].
    clock: u64,
    /// The last [`Detail::load`] given out.
    loads: u64,
    /// What changed since the last take, by key: the latest state of each.
    updates: BTreeMap<DetailKey, DetailUpdate>,
}

impl Default for Details {
    fn default() -> Self {
        Self::with_max_bytes(MAX_HELD_BYTES)
    }
}

impl Details {
    pub(crate) fn with_max_bytes(max_held_bytes: usize) -> Self {
        Details {
            held: HashMap::new(),
            bytes: 0,
            max_held_bytes,
            clock: 0,
            loads: 0,
            updates: BTreeMap::new(),
        }
    }
    /// Ask for `key` at `rev`: the first chunk's request and its load,
    /// unless it's already loading or loaded at that revision (then its
    /// state is reported again).
    pub(crate) fn start(&mut self, key: DetailKey, rev: u64) -> Option<(DetailRequest, u64)> {
        self.clock += 1;
        if let Some(held) = self.held.get_mut(&key)
            && held.rev == rev
            && !matches!(held.state, State::Failed(_))
        {
            held.used = self.clock;
            let update = update(&key, held);
            self.updates.insert(key, update);
            return None;
        }
        self.forget(&key);
        self.loads += 1;
        let load = self.loads;
        let detail =
            Detail { rev, load, text: String::new(), state: State::Loading, used: self.clock };
        self.note(&key, &detail);
        let request = DetailRequest {
            thread: key.thread.clone(),
            item: key.item,
            rev,
            part: key.part,
            offset: 0,
        };
        self.held.insert(key, detail);
        Some((request, load))
    }

    /// Refused before asking: say why.
    pub(crate) fn refuse(&mut self, key: DetailKey, why: String) {
        self.forget(&key);
        let state = DetailState::Failed(why);
        self.updates.insert(key.clone(), DetailUpdate { key, rev: 0, state });
    }

    /// A chunk came for load `load` of `key`: kept if that's what's being
    /// loaded, and the next chunk's request if there's more.
    pub(crate) fn chunk(
        &mut self,
        key: &DetailKey,
        load: u64,
        chunk: DetailChunk,
    ) -> Option<DetailRequest> {
        // Superseded: asked for again, at another revision, or let go.
        let held = self.held.get_mut(key).filter(|held| held.load == load)?;
        let rev = held.rev;
        if held.state != State::Loading {
            return None;
        }
        let fits = chunk.item == key.item
            && chunk.part == key.part
            && chunk.rev == rev
            && chunk.offset == held.text.len() as u64
            && chunk.total <= proto::MAX_DETAIL as u64
            && chunk.offset + chunk.text.len() as u64 <= chunk.total
            && chunk.text.len() <= proto::DETAIL_CHUNK
            // Nothing more to come, yet not done: it would never end.
            && (chunk.done() || !chunk.text.is_empty());
        if !fits {
            self.fail(key, load, "The computer sent an invalid item detail".to_owned());
            return None;
        }
        held.text.push_str(&chunk.text);
        self.bytes += chunk.text.len();
        let next = if chunk.done() {
            held.state = State::Ready { truncated: chunk.truncated };
            None
        } else {
            Some(DetailRequest {
                thread: key.thread.clone(),
                item: key.item,
                rev,
                part: key.part,
                offset: held.text.len() as u64,
            })
        };
        if next.is_none() {
            let update = update(key, held);
            self.updates.insert(key.clone(), update);
        }
        self.trim(key);
        next
    }

    /// Load `load` of `key` failed (if that's still what's loading).
    pub(crate) fn fail(&mut self, key: &DetailKey, load: u64, why: String) {
        let Some(held) = self.held.get_mut(key).filter(|held| held.load == load) else { return };
        self.bytes -= held.text.len();
        held.text = String::new();
        held.state = State::Failed(why);
        let update = update(key, held);
        self.updates.insert(key.clone(), update);
    }

    /// Item `item` of `thread` came again at revision `rev` (`None`: the
    /// host sent none): what's held for another revision is out of date.
    pub(crate) fn item_changed(&mut self, thread: &str, item: u64, rev: Option<u64>) {
        if self.held.is_empty() {
            return;
        }
        let outdated: Vec<DetailKey> = self
            .held
            .iter()
            .filter(|(k, held)| k.thread == thread && k.item == item && Some(held.rev) != rev)
            .map(|(k, _)| k.clone())
            .collect();
        for key in outdated {
            self.outdate(key);
        }
    }

    /// Let go of every detail of `thread` (it closed or opened again): what
    /// was held is out of date, and said so.
    pub(crate) fn forget_thread(&mut self, thread: &str) {
        self.updates.retain(|key, _| key.thread != thread);
        let keys: Vec<DetailKey> =
            self.held.keys().filter(|k| k.thread == thread).cloned().collect();
        for key in keys {
            self.outdate(key);
        }
    }

    /// A new connection: revisions from the last one mean nothing on it,
    /// so everything held is out of date.
    pub(crate) fn outdate_all(&mut self) {
        let keys: Vec<DetailKey> = self.held.keys().cloned().collect();
        for key in keys {
            self.outdate(key);
        }
    }

    pub(crate) fn clear(&mut self) {
        self.held.clear();
        self.bytes = 0;
        self.updates.clear();
    }

    pub(crate) fn take_updates(&mut self) -> Vec<DetailUpdate> {
        std::mem::take(&mut self.updates).into_values().collect()
    }

    fn outdate(&mut self, key: DetailKey) {
        let Some(held) = self.held.remove(&key) else { return };
        self.bytes -= held.text.len();
        let update = DetailUpdate { key: key.clone(), rev: held.rev, state: DetailState::Outdated };
        self.updates.insert(key, update);
    }

    fn forget(&mut self, key: &DetailKey) {
        if let Some(held) = self.held.remove(key) {
            self.bytes -= held.text.len();
        }
    }

    /// Past the cap, let the details used longest ago go (never `keep`,
    /// the one just added to), and say so.
    fn trim(&mut self, keep: &DetailKey) {
        while self.bytes > self.max_held_bytes {
            let oldest = self
                .held
                .iter()
                .filter(|(k, held)| *k != keep && !held.text.is_empty())
                .min_by_key(|(_, held)| held.used)
                .map(|(k, _)| k.clone());
            let Some(oldest) = oldest else { return };
            self.outdate(oldest);
        }
    }

    fn note(&mut self, key: &DetailKey, detail: &Detail) {
        self.updates.insert(key.clone(), update(key, detail));
    }
}

fn update(key: &DetailKey, detail: &Detail) -> DetailUpdate {
    let state = match &detail.state {
        State::Loading => DetailState::Loading,
        State::Failed(why) => DetailState::Failed(why.clone()),
        State::Ready { truncated } => {
            DetailState::Ready { text: detail.text.clone(), truncated: *truncated }
        }
    };
    DetailUpdate { key: key.clone(), rev: detail.rev, state }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(item: u64) -> DetailKey {
        DetailKey { thread: "t".into(), item, part: DetailPart::ToolOutput }
    }

    fn chunk(item: u64, rev: u64, offset: u64, text: &str, total: u64) -> DetailChunk {
        DetailChunk {
            item,
            rev,
            part: DetailPart::ToolOutput,
            offset,
            text: text.into(),
            total,
            truncated: false,
        }
    }

    /// Start loading `key` at `rev`: its load.
    fn load(d: &mut Details, key: DetailKey, rev: u64) -> u64 {
        d.start(key, rev).expect("a request").1
    }

    #[test]
    fn chunks_add_up_to_a_ready_detail() {
        let mut d = Details::default();
        let (first, l) = d.start(key(1), 7).unwrap();
        assert_eq!((first.offset, first.rev), (0, 7));
        assert_eq!(d.take_updates()[0].state, DetailState::Loading);
        let next = d.chunk(&key(1), l, chunk(1, 7, 0, "abc", 6)).unwrap();
        assert_eq!(next.offset, 3);
        assert!(d.take_updates().is_empty(), "nothing to show until it's whole");
        assert!(d.chunk(&key(1), l, chunk(1, 7, 3, "def", 6)).is_none());
        let ready = DetailState::Ready { text: "abcdef".into(), truncated: false };
        assert_eq!(d.take_updates()[0].state, ready);
        // Asked again at the same revision: nothing to fetch, its state again.
        assert!(d.start(key(1), 7).is_none());
        assert_eq!(d.take_updates()[0].state, ready);
    }

    #[test]
    fn a_superseded_reply_is_dropped() {
        let mut d = Details::default();
        let old = load(&mut d, key(1), 7);
        // The item changed and was asked for again at its new revision.
        let new = load(&mut d, key(1), 8);
        d.take_updates();
        assert!(d.chunk(&key(1), old, chunk(1, 7, 0, "old", 3)).is_none());
        assert!(d.take_updates().is_empty());
        assert!(d.chunk(&key(1), new, chunk(1, 8, 0, "new", 3)).is_none());
        let ready = DetailState::Ready { text: "new".into(), truncated: false };
        assert_eq!(d.take_updates()[0].state, ready);
    }

    #[test]
    fn a_leftover_reply_doesnt_fail_a_new_load_at_the_same_revision() {
        let mut d = Details::default();
        let first = load(&mut d, key(1), 7);
        d.chunk(&key(1), first, chunk(1, 7, 0, "abc", 6));
        // Let go mid-load (its thread opened again), then asked for again.
        d.forget_thread("t");
        let second = load(&mut d, key(1), 7);
        d.take_updates();
        // The first load's next chunk arrives late: dropped, not a failure.
        assert!(d.chunk(&key(1), first, chunk(1, 7, 3, "def", 6)).is_none());
        assert!(d.take_updates().is_empty());
        assert!(d.chunk(&key(1), second, chunk(1, 7, 0, "abcdef", 6)).is_none());
        let ready = DetailState::Ready { text: "abcdef".into(), truncated: false };
        assert_eq!(d.take_updates()[0].state, ready);
    }

    #[test]
    fn a_chunk_that_doesnt_fit_fails_it() {
        let mut d = Details::default();
        let l = load(&mut d, key(1), 7);
        // Not where the last one ended.
        d.chunk(&key(1), l, chunk(1, 7, 5, "abc", 9));
        assert!(matches!(d.take_updates()[0].state, DetailState::Failed(_)));
        // An empty chunk that isn't the end would never finish.
        let l = load(&mut d, key(2), 7);
        d.chunk(&key(2), l, chunk(2, 7, 0, "", 9));
        assert!(matches!(d.take_updates().last().unwrap().state, DetailState::Failed(_)));
        // A failed one may be asked for again.
        assert!(d.start(key(2), 7).is_some());
    }

    #[test]
    fn a_changed_item_or_a_new_connection_outdates_details() {
        let mut d = Details::default();
        let l = load(&mut d, key(1), 7);
        d.chunk(&key(1), l, chunk(1, 7, 0, "abc", 3));
        d.take_updates();
        d.item_changed("t", 1, Some(7));
        assert!(d.take_updates().is_empty(), "same revision: still good");
        d.item_changed("t", 1, Some(9));
        assert_eq!(d.take_updates()[0].state, DetailState::Outdated);
        assert_eq!(d.bytes, 0);
        let l = load(&mut d, key(2), 7);
        d.chunk(&key(2), l, chunk(2, 7, 0, "abc", 3));
        d.take_updates();
        d.outdate_all();
        assert_eq!(d.take_updates()[0].state, DetailState::Outdated);
        assert!(d.start(key(2), 7).is_some(), "fetched afresh");
    }

    #[test]
    fn past_the_cap_the_oldest_go() {
        let mut d = Details::default();
        let big = "x".repeat(proto::DETAIL_CHUNK);
        let per_item = 8;
        let total = (per_item * proto::DETAIL_CHUNK) as u64;
        let items = MAX_HELD_BYTES / (per_item * proto::DETAIL_CHUNK) + 1;
        for item in 0..items as u64 {
            let l = load(&mut d, key(item), 1);
            for i in 0..per_item as u64 {
                let offset = i * proto::DETAIL_CHUNK as u64;
                d.chunk(&key(item), l, chunk(item, 1, offset, &big, total));
            }
        }
        assert!(d.bytes <= MAX_HELD_BYTES);
        let updates = d.take_updates();
        let gone = updates.iter().find(|u| u.key == key(0)).unwrap();
        assert_eq!(gone.state, DetailState::Outdated, "the first one went");
        let last = updates.iter().find(|u| u.key == key(items as u64 - 1)).unwrap();
        assert!(matches!(last.state, DetailState::Ready { .. }));
    }

    #[test]
    fn phone_cap_evicts_past_8_mib_while_fitting_one_max_detail() {
        let mut d = Details::with_max_bytes(PHONE_MAX_HELD_BYTES);
        let big = "x".repeat(proto::DETAIL_CHUNK);
        // 5 x 4 MiB tool outputs: total 20 MiB offered, retained stays <= 8 MiB.
        let four_mib_chunks = (4 * 1024 * 1024) / proto::DETAIL_CHUNK;
        let four_mib = (four_mib_chunks * proto::DETAIL_CHUNK) as u64;
        for item in 0..5u64 {
            let l = load(&mut d, key(item), 1);
            for i in 0..four_mib_chunks as u64 {
                let offset = i * proto::DETAIL_CHUNK as u64;
                d.chunk(&key(item), l, chunk(item, 1, offset, &big, four_mib));
            }
        }
        assert!(d.bytes <= PHONE_MAX_HELD_BYTES, "phone cap must hold <= 8 MiB, got {}", d.bytes);
        let updates = d.take_updates();
        for evicted in 0..3u64 {
            let u = updates.iter().find(|u| u.key == key(evicted)).unwrap();
            assert_eq!(u.state, DetailState::Outdated, "item {evicted} should be evicted");
        }
        let newest = updates.iter().find(|u| u.key == key(4)).unwrap();
        assert!(matches!(newest.state, DetailState::Ready { .. }));

        // A single full-size 8 MiB (`proto::MAX_DETAIL`) detail still fits cleanly.
        let eight_mib_chunks = proto::MAX_DETAIL / proto::DETAIL_CHUNK;
        let eight_mib = (eight_mib_chunks * proto::DETAIL_CHUNK) as u64;
        let l = load(&mut d, key(99), 1);
        for i in 0..eight_mib_chunks as u64 {
            let offset = i * proto::DETAIL_CHUNK as u64;
            d.chunk(&key(99), l, chunk(99, 1, offset, &big, eight_mib));
        }
        assert_eq!(d.bytes, eight_mib as usize);
        let updates = d.take_updates();
        let full = updates.iter().find(|u| u.key == key(99)).unwrap();
        assert!(matches!(full.state, DetailState::Ready { .. }));
    }
}
