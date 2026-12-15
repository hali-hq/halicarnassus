//! Text files plugins open for reading, of any size.
//!
//! A file is never loaded whole. Opening it starts a background thread that
//! scans for line breaks and keeps a sparse index: the byte offset of every
//! [`STRIDE`]th line. Reading lines `a..b` seeks to the checkpoint at or
//! before `a` and reads forward from there. Memory stays at a few MB for a
//! file of many GB (8 bytes per 256 lines, plus a small cache of decoded
//! blocks for the native view).
//!
//! Reads are positional (`pread`), not a memory map: a file truncated under a
//! map turns the next access into SIGBUS, which would take the app down. With
//! `pread` it's a short read we report as an error.
//!
//! Once indexed, the same thread keeps following the file. It sleeps until
//! the app's file watcher ([`crate::watcher`]) says the path changed
//! ([`follow`] sets that up for files plugins open), then looks: if the file
//! grew (a log being written), the new bytes are indexed and a finished
//! search carries on over them; if it shrank, or the path now names another
//! file (a log rotated into place), it's opened again from the start. While
//! it keeps growing it looks again every [`SETTLE`] too, since the watcher
//! hands over a steady stream of writes only once a second. Nothing wakes
//! while the file doesn't change. After each change, [`TextFile::next_change`]
//! tells whoever waits (the native view), and the plugin gets `file-changed`.
//!
//! Searching (`file-find`) is another background thread per file: it reads
//! the file in chunks, finds the query with `memchr::memmem` and counts line
//! breaks on the way, so matches are kept as line numbers (up to
//! [`MAX_FIND_LINES`]), one per line, in order.
//!
//! Handles belong to the plugin id, like processes, so they survive hot
//! reloads. Plugins need the "read-files" capability (see
//! `crate::processes::grants`), checked in [`gate`].

use std::{
    collections::HashMap,
    fs::File,
    io,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Condvar, Mutex, OnceLock, RwLock,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::os::unix::fs::{FileExt as _, MetadataExt as _};
#[cfg(windows)]
use std::os::windows::fs::FileExt as _;

use futures::channel::oneshot;
use gpui::App;

use crate::{
    plugins::runtime::{Effect, HostState, t},
    watcher::{self, Scope},
};

pub mod disk;
pub mod draft;
pub mod drafts;

/// The capability plugins ask for in their manifest.
pub const CAPABILITY: &str = "read-files";

/// Lines between index checkpoints.
pub const STRIDE: u64 = 256;
/// Bytes read per call while indexing.
const INDEX_CHUNK: usize = 1 << 20;
/// Bytes read per call while reading lines.
const READ_CHUNK: usize = 64 << 10;
/// Looked at to guess whether a file is text.
const SNIFF: usize = 8 << 10;
/// Decoded blocks (of [`STRIDE`] lines) kept per file for the native view.
const CACHED_BLOCKS: usize = 24;
/// Where the native view cuts long lines.
pub const VIEW_LINE_BYTES: usize = 4 << 10;
/// Bytes read per call while searching.
const FIND_CHUNK: usize = 4 << 20;
/// Matching lines a search keeps: 8 MB of line numbers.
pub const MAX_FIND_LINES: usize = 1_000_000;
/// The longest query searched for.
const MAX_QUERY: usize = 1 << 10;
/// While a file keeps changing, it's looked at again this soon, without
/// waiting for the watcher (which hands over a steady stream of writes once
/// a second); a tailed log shows new lines at least this often.
const SETTLE: Duration = Duration::from_millis(500);

// ---- One file ------------------------------------------------------------------------

pub struct TextFile {
    path: PathBuf,
    /// `path` with links and `..` resolved: drafts are by this.
    canonical: PathBuf,
    /// The plugin asked to edit it (`file-edit`).
    pub edit: AtomicBool,
    /// Why a draft of it couldn't be loaded, if one couldn't.
    pub refused: Mutex<Option<String>>,
    /// Swapped for a new one when the file is replaced (see [`Change`]).
    file: RwLock<Arc<File>>,
    /// Bytes, as of the last check; grows with the file.
    size: AtomicU64,
    binary: bool,
    index: Mutex<Index>,
    cancel: AtomicBool,
    /// Set (and `woken` signalled) when the path may have changed, or the
    /// file was closed: the index thread looks then.
    wake: Mutex<bool>,
    woken: Condvar,
    /// Told once after the next change (see [`TextFile::next_change`]);
    /// dropped when the file is closed.
    waiters: Mutex<Vec<oneshot::Sender<()>>>,
    /// Bumped (under the `waiters` lock) at each change waiters are told of.
    version: AtomicU64,
    cache: Mutex<BlockCache>,
    /// The last search, if any.
    find: Mutex<Option<Arc<Find>>>,
    /// Bumped (under the cache lock) whenever the cache is cleared because
    /// the file grew or was reopened, so a block read before that isn't
    /// cached after it.
    generation: AtomicU64,
    /// Times the file was opened again (replaced or truncated).
    reopens: AtomicU64,
    /// Looks that found no change, so tests can wait for the index thread
    /// to stop looking.
    #[cfg(test)]
    quiet_looks: AtomicU64,
    /// A line `file-find-next` moved the views' cursor to, until they've
    /// moved it (effects apply after the plugin call, so a second call in
    /// the same frame would otherwise start from the old cursor). This
    /// computer's views only: a remote one's is in `remote_cursors`.
    pub pending_cursor: Mutex<Option<u64>>,
    /// Where the cursor of each remote view of the file is, by its exact
    /// mount ([`MountKey`]): no view here draws it, so nothing here moves
    /// it, and one device's go to line or find never moves another's.
    remote_cursors: Mutex<HashMap<MountKey, u64>>,
}

/// One remote view, exactly: its connection, its handle there, and the
/// view's id here (a view mounted again under the same handle is another).
/// A phone's has no id here (0).
pub type MountKey = (u64, u64, u64);

/// The most remote views' cursors one file keeps. Past it, those of views
/// that are gone make room; a live view's is never dropped for another's.
const MAX_REMOTE_CURSORS: usize = 64;

/// The key of the remote view `remote`.
pub fn mount_key(remote: &crate::plugins::registry::RemoteOrigin) -> MountKey {
    (remote.origin.conn, remote.origin.view, remote.mount.as_ref().map_or(0, |m| m.view_id))
}

impl TextFile {
    /// Where remote view `key`'s cursor is.
    pub fn remote_cursor(&self, key: MountKey) -> Option<u64> {
        self.remote_cursors.lock().unwrap().get(&key).copied()
    }

    /// Put remote view `key`'s cursor on `line`. At the cap, the cursors
    /// of views `live` says are gone go first; if every one is live, a new
    /// view gets none (its finds start from the top). Whether it's kept.
    pub fn set_remote_cursor(
        &self,
        key: MountKey,
        line: u64,
        live: impl Fn(MountKey) -> bool,
    ) -> bool {
        let mut cursors = self.remote_cursors.lock().unwrap();
        if cursors.len() >= MAX_REMOTE_CURSORS && !cursors.contains_key(&key) {
            cursors.retain(|key, _| live(*key));
            if cursors.len() >= MAX_REMOTE_CURSORS {
                return false;
            }
        }
        cursors.insert(key, line);
        true
    }
}

/// A search of one file for one query.
pub struct Find {
    pub query: String,
    pub case_sensitive: bool,
    cancel: AtomicBool,
    progress: Mutex<FindProgress>,
}

#[derive(Default)]
struct FindProgress {
    /// Lines with a match, ascending, each once.
    lines: Vec<u64>,
    scanned: u64,
    done: bool,
    capped: bool,
    /// Where the last line searched starts, and its number: a search that
    /// finished carries on from there when the file grows (that line may
    /// have been only partly written).
    resume: (u64, u64),
}

/// A snapshot of a search.
#[derive(Clone, Debug, PartialEq)]
pub struct FindInfo {
    pub query: String,
    pub case_sensitive: bool,
    pub matches: u64,
    pub scanned: u64,
    pub done: bool,
    pub capped: bool,
}

#[derive(Default)]
struct Index {
    /// `checkpoints[k]` is the byte offset where line `k * STRIDE` starts.
    checkpoints: Vec<u64>,
    /// Lines so far: complete ones, plus an unterminated last line once
    /// indexing has caught up with the end (`tail`).
    lines: u64,
    /// The last line counted in `lines` has no line break (yet).
    tail: bool,
    scanned: u64,
    done: bool,
    error: Option<String>,
    /// The longest line so far, without its line break.
    longest: u64,
    /// Where the line being indexed starts.
    line_start: u64,
    /// Bytes that aren't UTF-8 were found (only looked for up to
    /// [`draft::MAX_BYTES`]); and the start of a character cut by the end
    /// of the last chunk read.
    not_utf8: bool,
    utf8_carry: Vec<u8>,
}

/// How a pass of indexing ended.
enum Indexed {
    /// It reached the end.
    Caught,
    /// The file was closed, or reading failed (the error is shown).
    Stopped,
    /// The file got shorter while it was read (truncated, say, by a log
    /// rotation): open it again.
    Shrank,
}

/// What a check of an indexed file found.
#[derive(Debug, PartialEq)]
enum Change {
    Same,
    /// It's longer: index the rest.
    Grew(u64),
    /// It's shorter, or the path names another file now: start over.
    Replaced,
}

#[derive(Default)]
struct BlockCache {
    /// (block number, lines), most recently used last.
    blocks: Vec<(u64, Arc<[String]>)>,
}

/// A snapshot of a file's indexing progress.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    pub path: PathBuf,
    pub size: u64,
    pub lines: u64,
    pub indexed: u64,
    pub done: bool,
    pub binary: bool,
    pub error: Option<String>,
}

impl TextFile {
    /// Open `path` and start indexing it on a background thread.
    pub fn open(path: &Path) -> io::Result<Arc<TextFile>> {
        let (file, meta) = crate::plugins::fs::open_regular_file(path)?;
        let size = meta.len();
        let mut sniff = vec![0; SNIFF.min(size as usize)];
        let n = read_full(&file, &mut sniff, 0)?;
        let binary = sniff[..n].contains(&0);
        let text = Arc::new(TextFile {
            path: path.to_owned(),
            canonical: std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned()),
            edit: AtomicBool::new(false),
            refused: Mutex::new(None),
            file: RwLock::new(Arc::new(file)),
            size: AtomicU64::new(size),
            binary,
            index: Mutex::new(Index { checkpoints: vec![0], ..Index::default() }),
            cancel: AtomicBool::new(false),
            wake: Mutex::new(false),
            woken: Condvar::new(),
            waiters: Mutex::new(Vec::new()),
            version: AtomicU64::new(0),
            cache: Mutex::new(BlockCache::default()),
            find: Mutex::new(None),
            generation: AtomicU64::new(0),
            reopens: AtomicU64::new(0),
            #[cfg(test)]
            quiet_looks: AtomicU64::new(0),
            pending_cursor: Mutex::new(None),
            remote_cursors: Mutex::new(HashMap::new()),
        });
        let worker = text.clone();
        std::thread::Builder::new()
            .name("textfile-index".into())
            .spawn(move || worker.index_and_watch())?;
        Ok(text)
    }

    pub fn info(&self) -> Info {
        let index = self.index.lock().unwrap();
        Info {
            path: self.path.clone(),
            size: self.size(),
            lines: index.lines,
            indexed: index.scanned,
            done: index.done,
            binary: self.binary,
            error: index.error.clone(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether it can be edited, as far as is known: not while indexing
    /// hasn't got to a long line or a bad byte yet.
    pub fn editable(&self) -> Result<(), String> {
        let refused = self.refused.lock().unwrap().clone();
        let index = self.index.lock().unwrap();
        let why = if self.size() > draft::MAX_BYTES {
            draft::TOO_BIG
        } else if self.binary {
            draft::BINARY
        } else if index.longest > draft::MAX_LINE {
            draft::LONG_LINE
        } else if index.not_utf8 || (index.done && !index.utf8_carry.is_empty()) {
            draft::NOT_UTF8
        } else if let Some(why) = refused {
            return Err(why);
        } else {
            return Ok(());
        };
        Err(why.to_owned())
    }

    fn size(&self) -> u64 {
        self.size.load(Ordering::Relaxed)
    }

    /// The open file (it's swapped when the file is replaced).
    fn handle(&self) -> Arc<File> {
        self.file.read().unwrap().clone()
    }

    /// Lines available so far (grows while indexing).
    pub fn line_count(&self) -> u64 {
        self.index.lock().unwrap().lines
    }

    pub fn is_indexed(&self) -> bool {
        self.index.lock().unwrap().done
    }

    /// Stop indexing and searching (the file was closed).
    fn cancel(&self) {
        {
            // Under the lock `next_change` checks it in, so no waiter is
            // added after the rest are let go.
            let mut waiters = self.waiters.lock().unwrap();
            self.cancel.store(true, Ordering::Relaxed);
            waiters.clear();
        }
        self.wake();
        let find = self.find.lock().unwrap().take();
        if let Some(find) = find {
            find.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// The path may have changed: have the index thread look.
    pub fn wake(&self) {
        *self.wake.lock().unwrap() = true;
        self.woken.notify_one();
    }

    /// Sleep until [`TextFile::wake`], or `timeout` if there is one; false
    /// once the file is closed.
    fn wait(&self, timeout: Option<Duration>) -> bool {
        let deadline = timeout.map(|t| Instant::now() + t);
        let mut woken = self.wake.lock().unwrap();
        while !*woken {
            match deadline {
                None => woken = self.woken.wait(woken).unwrap(),
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    woken = self.woken.wait_timeout(woken, left).unwrap().0;
                }
            }
        }
        *woken = false;
        !self.cancel.load(Ordering::Relaxed)
    }

    /// Counts the changes [`TextFile::next_change`] tells of.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    /// Resolves once the file has changed since [`TextFile::version`] said
    /// `seen` (at once if it has): it grew and the new part is indexed, it
    /// was opened again, indexing finished or failed. Fails (the sender is
    /// dropped) once the file is closed.
    pub fn next_change(&self, seen: u64) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        let mut waiters = self.waiters.lock().unwrap();
        if self.cancel.load(Ordering::Relaxed) {
            return rx;
        }
        if self.version() != seen {
            let _ = tx.send(());
        } else {
            // Views that went away leave theirs behind.
            waiters.retain(|w| !w.is_canceled());
            waiters.push(tx);
        }
        rx
    }

    /// Tell everyone waiting for a change.
    fn changed(&self) {
        let waiters = {
            let mut waiters = self.waiters.lock().unwrap();
            self.version.fetch_add(1, Ordering::Release);
            std::mem::take(&mut *waiters)
        };
        for waiter in waiters {
            let _ = waiter.send(());
        }
    }

    /// Search for `query` on a background thread, replacing the last
    /// search; an empty query just stops it. Without `case_sensitive`,
    /// ASCII letters match either case.
    pub fn find(self: &Arc<Self>, query: &str, case_sensitive: bool) {
        let mut current = self.find.lock().unwrap();
        if current.as_ref().is_some_and(|f| f.query == query && f.case_sensitive == case_sensitive)
        {
            return;
        }
        if let Some(old) = current.take() {
            old.cancel.store(true, Ordering::Relaxed);
        }
        if query.is_empty() || query.len() > MAX_QUERY {
            return;
        }
        let find = Arc::new(Find::new(query, case_sensitive));
        *current = Some(find.clone());
        drop(current);
        self.spawn_search(&find);
    }

    fn spawn_search(self: &Arc<Self>, find: &Arc<Find>) {
        let file = self.clone();
        let worker = find.clone();
        let spawned = std::thread::Builder::new()
            .name("textfile-find".into())
            .spawn(move || file.search(&worker));
        if spawned.is_err() {
            find.progress.lock().unwrap().done = true;
        }
    }

    /// The file grew: a finished search carries on over the new bytes.
    fn resume_search(self: &Arc<Self>) {
        let Some(find) = self.current_find() else { return };
        {
            let mut progress = find.progress.lock().unwrap();
            if !progress.done || progress.capped {
                return;
            }
            progress.done = false;
        }
        self.spawn_search(&find);
    }

    /// The last search, if any.
    pub fn current_find(&self) -> Option<Arc<Find>> {
        self.find.lock().unwrap().clone()
    }

    /// Search in passes: each one up to the size the file had when it
    /// began, ending at the start of the last line it saw (that line may
    /// still be being written, or a match may run past the size). If the
    /// file grew meanwhile, another pass carries on from there; the size is
    /// checked under the progress lock, where `resume_search` looks.
    #[cfg_attr(
        dylint_lib = "hal_lints",
        expect(
            non_local_effect_before_unhandled_error,
            reason = "a read that fails ends the search: what's found so far stands"
        )
    )]
    fn search(&self, find: &Find) {
        let mut needle = find.query.as_bytes().to_vec();
        if !find.case_sensitive {
            needle.make_ascii_lowercase();
        }
        let finder = memchr::memmem::Finder::new(&needle);
        // Read a little past each chunk so a match across its end is found;
        // only matches starting inside the chunk count.
        let overlap = needle.len() - 1;
        let mut buf = vec![0; FIND_CHUNK + overlap];
        let file = self.handle();
        let mut found = Vec::new();
        loop {
            let (mut offset, mut line) = find.progress.lock().unwrap().resume;
            // Where the line being searched starts.
            let mut line_start = offset;
            let size = self.size();
            while offset < size {
                if find.cancel.load(Ordering::Relaxed) {
                    return;
                }
                let want = (FIND_CHUNK + overlap)
                    .min(usize::try_from(size - offset).unwrap_or(usize::MAX));
                let n = match read_full(&file, &mut buf[..want], offset) {
                    Ok(n) if n > 0 => n,
                    // Shrunk (it's reopened, cancelling this) or unreadable:
                    // what's found so far stands.
                    _ => break,
                };
                if !find.case_sensitive {
                    buf[..n].make_ascii_lowercase();
                }
                let chunk = n.min(FIND_CHUNK);
                let mut counted = 0;
                let mut last = None;
                for pos in finder.find_iter(&buf[..n]) {
                    if pos >= chunk {
                        break;
                    }
                    line += newlines(&buf[counted..pos]);
                    counted = pos;
                    if last != Some(line) {
                        found.push(line);
                        last = Some(line);
                    }
                }
                line += newlines(&buf[counted..chunk]);
                if let Some(pos) = memchr::memrchr(b'\n', &buf[..chunk]) {
                    line_start = offset + pos as u64 + 1;
                }
                offset += chunk as u64;
                let mut progress = find.progress.lock().unwrap();
                // The line a pass resumes at may have matched already.
                let repeat = progress.lines.last().is_some_and(|l| found.first() == Some(l));
                let room = MAX_FIND_LINES - progress.lines.len();
                #[expect(
                    clippy::iter_with_drain,
                    reason = "`found` is refilled every chunk: draining it keeps its allocation"
                )]
                let fresh = found.drain(..).skip(usize::from(repeat));
                if fresh.len() > room {
                    progress.capped = true;
                }
                progress.lines.extend(fresh.take(room));
                progress.scanned = progress.scanned.max(offset);
                if progress.capped {
                    progress.done = true;
                    return;
                }
            }
            let mut progress = find.progress.lock().unwrap();
            progress.resume = (line_start, line);
            if self.size() <= size || find.cancel.load(Ordering::Relaxed) {
                progress.done = true;
                return;
            }
        }
    }

    /// Index the file, then follow it until it's closed: index what's
    /// appended, and start over when it's replaced. It looks when woken
    /// ([`TextFile::wake`]), and while the file keeps changing, every
    /// [`SETTLE`] as well.
    fn index_and_watch(self: &Arc<Self>) {
        // The last look found a change: look again soon.
        let mut settling = false;
        loop {
            match self.index_to_end() {
                Indexed::Caught => self.changed(),
                Indexed::Stopped => {
                    self.changed();
                    return;
                }
                Indexed::Shrank => {
                    if self.reopen() {
                        continue;
                    }
                    self.changed();
                    return;
                }
            }
            let change = loop {
                if !self.wait(settling.then_some(SETTLE)) {
                    return;
                }
                match self.check() {
                    Change::Same => {
                        settling = false;
                        #[cfg(test)]
                        self.quiet_looks.fetch_add(1, Ordering::Relaxed);
                    }
                    change => break change,
                }
            };
            settling = true;
            match change {
                Change::Grew(size) => {
                    self.size.store(size, Ordering::Relaxed);
                    self.index.lock().unwrap().done = false;
                    self.clear_cache();
                }
                Change::Replaced => {
                    if !self.reopen() {
                        self.changed();
                        return;
                    }
                }
                Change::Same => {}
            }
        }
    }

    /// (reopens, generation): changes when the file is reopened, and when
    /// it grows, so whatever was worked out from its lines can be redone.
    pub fn changes(&self) -> (u64, u64) {
        (self.reopens.load(Ordering::Relaxed), self.generation.load(Ordering::Relaxed))
    }

    fn clear_cache(&self) {
        let mut cache = self.cache.lock().unwrap();
        cache.blocks.clear();
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// Whether the file grew, shrank or was replaced since the last check.
    /// A path that's gone (deleted, or mid-rotation) counts as no change.
    fn check(&self) -> Change {
        let Ok(open) = self.handle().metadata() else { return Change::Same };
        let Ok(now) = std::fs::metadata(&self.path) else { return Change::Same };
        let size = self.size();
        #[cfg(unix)]
        let swapped = (now.dev(), now.ino()) != (open.dev(), open.ino());
        // TODO: Windows can give a replaced file the creation time of the one it
        // replaced (file tunneling): compare file ids once they're stable in std.
        #[cfg(windows)]
        let swapped = now.created().ok() != open.created().ok();
        if swapped || open.len() < size {
            Change::Replaced
        } else if open.len() > size {
            Change::Grew(open.len())
        } else {
            Change::Same
        }
    }

    /// Open the path again and start over: index, cache and search.
    /// Returns whether that worked (if not, the error is shown).
    fn reopen(self: &Arc<Self>) -> bool {
        let (file, meta) = match crate::plugins::fs::open_regular_file(&self.path) {
            Ok(opened) => opened,
            Err(err) => {
                self.fail(&err.to_string());
                return false;
            }
        };
        *self.file.write().unwrap() = Arc::new(file);
        // A new file: whether it can be edited is checked again.
        *self.refused.lock().unwrap() = None;
        self.reopens.fetch_add(1, Ordering::Relaxed);
        self.size.store(meta.len(), Ordering::Relaxed);
        *self.index.lock().unwrap() = Index { checkpoints: vec![0], ..Index::default() };
        self.clear_cache();
        // Search again for the same thing; under one lock, so a query the
        // user types meanwhile isn't replaced by the old one.
        let mut current = self.find.lock().unwrap();
        let again = current.take().map(|old| {
            old.cancel.store(true, Ordering::Relaxed);
            Arc::new(Find::new(&old.query, old.case_sensitive))
        });
        current.clone_from(&again);
        drop(current);
        if let Some(find) = again {
            self.spawn_search(&find);
        }
        true
    }

    /// Index from where indexing got to up to the file's size, then let a
    /// finished search carry on over what's new.
    fn index_to_end(self: &Arc<Self>) -> Indexed {
        let (mut offset, mut lines, mut line_start, mut longest, mut carry) = {
            let mut index = self.index.lock().unwrap();
            // An unterminated last line counted before is counted again
            // when its line break turns up (or at the end).
            if std::mem::take(&mut index.tail) {
                index.lines -= 1;
            }
            let carry = std::mem::take(&mut index.utf8_carry);
            (index.scanned, index.lines, index.line_start, index.longest, carry)
        };
        let mut not_utf8 = false;
        let size = self.size();
        let file = self.handle();
        let mut buf = vec![0; INDEX_CHUNK];
        let mut last_byte = b'\n';
        let mut fresh = Vec::new();
        while offset < size {
            if self.cancel.load(Ordering::Relaxed) {
                return Indexed::Stopped;
            }
            let want = INDEX_CHUNK.min(usize::try_from(size - offset).unwrap_or(usize::MAX));
            let n = match read_full(&file, &mut buf[..want], offset) {
                Ok(n) if n == want => n,
                Ok(_) => return Indexed::Shrank,
                Err(err) => {
                    self.fail(&err.to_string());
                    return Indexed::Stopped;
                }
            };
            for pos in memchr::memchr_iter(b'\n', &buf[..n]) {
                lines += 1;
                let at = offset + pos as u64;
                // The \r of a CRLF ending isn't part of the line.
                let before = if pos > 0 { buf[pos - 1] } else { last_byte };
                let cr = u64::from(at > line_start && before == b'\r');
                longest = longest.max(at - line_start - cr);
                line_start = at + 1;
                if lines.is_multiple_of(STRIDE) {
                    fresh.push(at + 1);
                }
            }
            if size <= draft::MAX_BYTES && !utf8_chunk(&mut carry, &buf[..n]) {
                not_utf8 = true;
            }
            last_byte = buf[n - 1];
            offset += n as u64;
            let mut index = self.index.lock().unwrap();
            index.checkpoints.append(&mut fresh);
            index.lines = lines;
            index.scanned = offset;
            index.longest = longest.max(offset - line_start);
            index.not_utf8 |= not_utf8;
        }
        {
            let mut index = self.index.lock().unwrap();
            if size > 0 && last_byte != b'\n' {
                index.lines += 1;
                index.tail = true;
            }
            index.line_start = line_start;
            index.utf8_carry = carry;
            index.done = true;
        }
        // A no-op unless a search finished before these bytes came.
        self.resume_search();
        Indexed::Caught
    }

    fn fail(&self, message: &str) {
        let mut index = self.index.lock().unwrap();
        index.error = Some(message.to_owned());
        index.done = true;
    }

    /// Up to `count` lines from `start`, cut at `max_line_bytes` (marked "…").
    pub fn lines(&self, start: u64, count: usize, max_line_bytes: usize) -> Vec<String> {
        let (from, available) = {
            let index = self.index.lock().unwrap();
            if start >= index.lines {
                return Vec::new();
            }
            (index.checkpoints[(start / STRIDE) as usize], index.lines)
        };
        let count = count.min((available - start) as usize);
        let file = self.handle();
        let mut reader = LineReader::new(&file, from, self.size());
        for _ in 0..start % STRIDE {
            if !reader.skip_line() {
                return Vec::new();
            }
        }
        let mut out = Vec::with_capacity(count);
        let mut bytes = Vec::new();
        for ix in 0..count {
            bytes.clear();
            // The end of the last line wanted needn't be found: a huge final
            // line would mean scanning all of it.
            let last = ix + 1 == count;
            let Some(cut) = reader.read_line(&mut bytes, max_line_bytes, last) else {
                break;
            };
            if bytes.last() == Some(&b'\r') {
                bytes.pop();
            }
            let mut line = String::from_utf8_lossy(&bytes).into_owned();
            if cut {
                line.push('…');
            }
            out.push(line);
        }
        out
    }

    /// Lines `first..=last` joined with line breaks, each cut at
    /// `max_line` bytes, stopping once about `budget` bytes are copied. One
    /// pass over the file; meant for a background thread (a line longer
    /// than `max_line` is still read to its end to find the next one).
    pub fn copy_range(&self, first: u64, last: u64, max_line: usize, budget: usize) -> String {
        let from = {
            let index = self.index.lock().unwrap();
            if first >= index.lines {
                return String::new();
            }
            index.checkpoints[(first / STRIDE) as usize]
        };
        let file = self.handle();
        let mut reader = LineReader::new(&file, from, self.size());
        for _ in 0..first % STRIDE {
            if !reader.skip_line() {
                return String::new();
            }
        }
        let mut out = Vec::new();
        let mut bytes = Vec::new();
        for line in first..=last {
            let room = budget.saturating_sub(out.len());
            if room == 0 {
                break;
            }
            bytes.clear();
            // The last line wanted, or one the budget cuts, needn't be read
            // to its end.
            let stop = line == last || room <= max_line;
            if reader.read_line(&mut bytes, max_line.min(room), stop).is_none() {
                break;
            }
            if bytes.last() == Some(&b'\r') {
                bytes.pop();
            }
            if line > first {
                out.push(b'\n');
            }
            out.extend_from_slice(&bytes);
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Block `n` (lines `n * STRIDE ..`) decoded for display, cached. Only
    /// complete blocks are cached, so a block at the indexing frontier is
    /// read again once more of it is known.
    pub fn block(&self, n: u64) -> Arc<[String]> {
        let mut cache = self.cache.lock().unwrap();
        if let Some(ix) = cache.blocks.iter().position(|(b, _)| *b == n) {
            let entry = cache.blocks.remove(ix);
            let lines = entry.1.clone();
            cache.blocks.push(entry);
            return lines;
        }
        drop(cache);
        let generation = self.generation.load(Ordering::Relaxed);
        let lines = Arc::from(self.lines(n * STRIDE, STRIDE as usize, VIEW_LINE_BYTES));
        let (available, done) = {
            let index = self.index.lock().unwrap();
            (index.lines, index.done)
        };
        if done || (n + 1) * STRIDE <= available {
            let mut cache = self.cache.lock().unwrap();
            // The file grew or was reopened while we read: don't keep it.
            if self.generation.load(Ordering::Relaxed) != generation {
                return lines;
            }
            if cache.blocks.len() >= CACHED_BLOCKS {
                cache.blocks.remove(0);
            }
            cache.blocks.push((n, lines.clone()));
        }
        lines
    }
}

impl Find {
    /// Search a draft's text, line by line.
    fn search_rope(&self, rope: &ropey::Rope) {
        let finder = memchr::memmem::Finder::new(self.query.as_bytes());
        let lowered;
        let finder = if self.case_sensitive {
            finder
        } else {
            lowered = self.query.to_ascii_lowercase();
            memchr::memmem::Finder::new(lowered.as_bytes())
        };
        let (mut lines, mut scanned, mut capped) = (Vec::new(), 0, false);
        for (n, line) in rope.lines().enumerate() {
            if self.cancel.load(Ordering::Relaxed) {
                return;
            }
            let text: std::borrow::Cow<'_, str> = line.into();
            let hay = if self.case_sensitive || !text.bytes().any(|b| b.is_ascii_uppercase()) {
                text
            } else {
                text.to_ascii_lowercase().into()
            };
            if finder.find(hay.as_bytes()).is_some() {
                if lines.len() == MAX_FIND_LINES {
                    capped = true;
                    break;
                }
                lines.push(n as u64);
            }
            scanned += line.len_bytes() as u64;
        }
        let mut progress = self.progress.lock().unwrap();
        (progress.lines, progress.scanned, progress.capped, progress.done) =
            (lines, scanned, capped, true);
    }

    fn new(query: &str, case_sensitive: bool) -> Find {
        Find {
            query: query.to_owned(),
            case_sensitive,
            cancel: AtomicBool::new(false),
            progress: Mutex::new(FindProgress::default()),
        }
    }

    pub fn info(&self) -> FindInfo {
        let progress = self.progress.lock().unwrap();
        FindInfo {
            query: self.query.clone(),
            case_sensitive: self.case_sensitive,
            matches: progress.lines.len() as u64,
            scanned: progress.scanned,
            done: progress.done,
            capped: progress.capped,
        }
    }

    /// Which matching line `line` is (0-based), if it's one.
    pub fn index_of(&self, line: u64) -> Option<u64> {
        let progress = self.progress.lock().unwrap();
        progress.lines.binary_search(&line).ok().map(|ix| ix as u64)
    }

    /// The first matching line after `from` (`forward`) or before it,
    /// wrapping around; from the start (or the end) without `from`.
    pub fn next(&self, from: Option<u64>, forward: bool) -> Option<u64> {
        let progress = self.progress.lock().unwrap();
        let lines = &progress.lines;
        let (first, last) = (*lines.first()?, *lines.last()?);
        Some(match (from, forward) {
            (None, true) => first,
            (None, false) => last,
            (Some(from), true) => {
                lines.get(lines.partition_point(|&l| l <= from)).copied().unwrap_or(first)
            }
            (Some(from), false) => {
                let ix = lines.partition_point(|&l| l < from);
                if ix == 0 { last } else { lines[ix - 1] }
            }
        })
    }
}

/// Feed `bytes` to a running UTF-8 check; `carry` holds a character the
/// last chunk cut. False once a byte isn't UTF-8.
fn utf8_chunk(carry: &mut Vec<u8>, mut bytes: &[u8]) -> bool {
    while !carry.is_empty() {
        let Some((&byte, rest)) = bytes.split_first() else { return true };
        carry.push(byte);
        bytes = rest;
        match std::str::from_utf8(carry) {
            Ok(_) => carry.clear(),
            Err(err) if err.error_len().is_some() => return false,
            Err(_) => {}
        }
    }
    match std::str::from_utf8(bytes) {
        Ok(_) => true,
        Err(err) if err.error_len().is_some() => false,
        Err(err) => {
            carry.extend_from_slice(&bytes[err.valid_up_to()..]);
            true
        }
    }
}

/// Line breaks in `bytes`.
fn newlines(bytes: &[u8]) -> u64 {
    memchr::memchr_iter(b'\n', bytes).count() as u64
}

/// `read_at` until `buf` is full or the file ends. Returns the bytes read.
fn read_full(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        #[cfg(unix)]
        let read = file.read_at(&mut buf[filled..], offset + filled as u64);
        #[cfg(windows)]
        let read = file.seek_read(&mut buf[filled..], offset + filled as u64);
        match read {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(filled)
}

/// Reads lines forward from an offset in buffered chunks.
struct LineReader<'a> {
    file: &'a File,
    /// File offset of `buf[0]`.
    buf_at: u64,
    buf: Vec<u8>,
    pos: usize,
    end: u64,
}

impl<'a> LineReader<'a> {
    fn new(file: &'a File, from: u64, end: u64) -> Self {
        LineReader { file, buf_at: from, buf: Vec::new(), pos: 0, end }
    }

    /// Make sure there are unread bytes; false at the end of the file.
    fn fill(&mut self) -> bool {
        if self.pos < self.buf.len() {
            return true;
        }
        self.buf_at += self.buf.len() as u64;
        self.pos = 0;
        let want = READ_CHUNK.min(self.end.saturating_sub(self.buf_at) as usize);
        self.buf.resize(want, 0);
        let n = read_full(self.file, &mut self.buf, self.buf_at).unwrap_or(0);
        self.buf.truncate(n);
        n > 0
    }

    fn skip_line(&mut self) -> bool {
        loop {
            if !self.fill() {
                return false;
            }
            match memchr::memchr(b'\n', &self.buf[self.pos..]) {
                Some(i) => {
                    self.pos += i + 1;
                    return true;
                }
                None => self.pos = self.buf.len(),
            }
        }
    }

    /// The next line into `out`, at most `max` bytes. `Some(cut)` if there
    /// was a line; `stop_when_cut`: don't look for the end of a cut line.
    fn read_line(&mut self, out: &mut Vec<u8>, max: usize, stop_when_cut: bool) -> Option<bool> {
        let mut cut = false;
        let mut any = false;
        loop {
            if !self.fill() {
                return any.then_some(cut);
            }
            any = true;
            let rest = &self.buf[self.pos..];
            let (chunk, found) = match memchr::memchr(b'\n', rest) {
                Some(i) => (&rest[..i], Some(i)),
                None => (rest, None),
            };
            let room = max.saturating_sub(out.len());
            if chunk.len() > room {
                out.extend_from_slice(&chunk[..floor_char_boundary(chunk, room)]);
                cut = true;
            } else if !cut {
                out.extend_from_slice(chunk);
            }
            match found {
                Some(i) => {
                    self.pos += i + 1;
                    return Some(cut);
                }
                None => {
                    self.pos = self.buf.len();
                    if cut && stop_when_cut {
                        return Some(true);
                    }
                }
            }
        }
    }
}

/// The largest `n <= max` that doesn't split a UTF-8 sequence in `bytes`.
fn floor_char_boundary(bytes: &[u8], max: usize) -> usize {
    let mut n = max.min(bytes.len());
    // Continuation bytes are 0b10xxxxxx; back up at most 3 of them.
    while n > 0 && n < bytes.len() && max - n < 4 && (bytes[n] & 0xC0) == 0x80 {
        n -= 1;
    }
    n
}

// ---- The registry --------------------------------------------------------------------

#[derive(Default)]
struct Registry {
    files: Mutex<HashMap<(String, u32), Arc<TextFile>>>,
    next: AtomicU32,
}

fn registry() -> &'static Registry {
    static GLOBAL: OnceLock<Registry> = OnceLock::new();
    GLOBAL.get_or_init(Registry::default)
}

/// Open `file` as `plugin`'s `handle`, as `file-open` would.
#[cfg(test)]
pub fn open_as(plugin: &str, handle: u32, file: Arc<TextFile>) {
    registry().files.lock().unwrap().insert((plugin.to_owned(), handle), file);
}

/// What a view and its highlighting read lines from: the file on disk, or
/// a draft's text.
#[derive(Clone)]
pub enum Source {
    Disk(Arc<TextFile>),
    Draft(ropey::Rope),
}

impl Source {
    pub fn line_count(&self) -> u64 {
        match self {
            Source::Disk(file) => file.line_count(),
            Source::Draft(rope) => rope.len_lines() as u64,
        }
    }

    /// Line `line`, without its line ending (cut at [`VIEW_LINE_BYTES`]
    /// from disk).
    pub fn line(&self, line: u64) -> String {
        match self {
            Source::Disk(file) => {
                file.block(line / STRIDE).get((line % STRIDE) as usize).cloned().unwrap_or_default()
            }
            Source::Draft(rope) if line < rope.len_lines() as u64 => {
                let line = rope.line(usize::try_from(line).unwrap_or(usize::MAX));
                draft::content(line.into()).into_owned()
            }
            Source::Draft(_) => String::new(),
        }
    }

    /// Block `n` (lines `n * STRIDE ..`).
    pub fn block(&self, n: u64) -> Arc<[String]> {
        match self {
            Source::Disk(file) => file.block(n),
            Source::Draft(_) => (n * STRIDE..((n + 1) * STRIDE).min(self.line_count()))
                .map(|l| self.line(l))
                .collect(),
        }
    }
}

/// The open files of `key`'s plugin that are `key`'s file.
fn files_of(key: &drafts::Key) -> Vec<Arc<TextFile>> {
    let files = registry().files.lock().unwrap();
    files
        .iter()
        .filter(|((plugin, _), f)| *plugin == key.0 && f.canonical == key.1)
        .map(|(_, f)| f.clone())
        .collect()
}

/// The plugin's handles of `key`'s file.
fn handles_of(key: &drafts::Key) -> Vec<u32> {
    let files = registry().files.lock().unwrap();
    files
        .iter()
        .filter(|((plugin, _), f)| *plugin == key.0 && f.canonical == key.1)
        .map(|((_, h), _)| *h)
        .collect()
}

/// The draft key of `plugin`'s view of `file`.
pub fn draft_key(plugin: &str, file: &TextFile) -> drafts::Key {
    (plugin.to_owned(), file.canonical.clone())
}

/// A plugin's open file, for the native view.
pub fn get(plugin: &str, handle: u32) -> Option<Arc<TextFile>> {
    registry().files.lock().unwrap().get(&(plugin.to_owned(), handle)).cloned()
}

/// Close everything a plugin opened (it was disabled, or declined).
pub fn close_plugin(plugin: &str) {
    registry().files.lock().unwrap().retain(|(owner, _), file| {
        let keep = owner != plugin;
        if !keep {
            file.cancel();
        }
        keep
    });
}

// ---- Host functions ------------------------------------------------------------------

fn gate(host: &mut HostState, ask: bool) -> Result<(), String> {
    crate::processes::grants::gate(host, CAPABILITY, "read files", ask)
}

pub fn open(host: &mut HostState, path: &str) -> Result<u32, String> {
    gate(host, true)?;
    if crate::remote::is_secret(Path::new(path)) {
        return Err(format!("{path}: the app's own, not for plugins."));
    }
    let file = TextFile::open(Path::new(path)).map_err(|err| format!("{path}: {err}"))?;
    let handle = registry().next.fetch_add(1, Ordering::Relaxed) + 1;
    registry().files.lock().unwrap().insert((host.plugin_id.clone(), handle), file);
    host.effects.push(Effect::FollowFile(handle));
    Ok(handle)
}

/// Follow `plugin`'s open file `handle` on the file watcher until it's
/// closed: wake its index thread when the path changes, and send the plugin
/// `file-changed` after each change that thread finds.
pub fn follow(plugin: &str, handle: u32, cx: &mut App) {
    let Some(file) = get(plugin, handle) else { return };
    let weak = Arc::downgrade(&file);
    let path = file.path().to_owned();
    drop(file);
    let handler: watcher::Handler = {
        let (weak, plugin) = (weak.clone(), plugin.to_owned());
        Rc::new(move |change, _| match change {
            Ok(_) => {
                if let Some(file) = weak.upgrade() {
                    file.wake();
                }
            }
            Err(err) => plugin_log!(&plugin, "[files] {plugin}: can't follow a file: {err}"),
        })
    };
    let watch = watcher::watch(&path, Scope::Path, handler, cx)
        .inspect_err(|err| {
            plugin_log!(plugin, "[files] {plugin}: can't follow {}: {err}", path.display());
        })
        .ok();
    let plugin = plugin.to_owned();
    cx.spawn(async move |cx| {
        let mut seen = weak.upgrade().map_or(0, |file| file.version());
        loop {
            let Some(next) = weak.upgrade().map(|file| file.next_change(seen)) else { break };
            // Fails once the file is closed.
            if next.await.is_err() {
                break;
            }
            // Read before telling: a change while the plugin handles this
            // one is told next time round.
            let Some(file) = weak.upgrade() else { break };
            seen = file.version();
            drop(file);
            cx.update(|cx| {
                let event = t::HostEvent::FileChanged(handle);
                let _ = crate::plugins::registry::deliver(&plugin, &event, cx);
                // Only it may draw something else.
                crate::plugins::interests::bump(
                    crate::plugins::interests::Change::plugin(&plugin),
                    cx,
                );
            });
        }
        if let Some(id) = watch {
            cx.update(|cx| watcher::unwatch(id, cx));
        }
    })
    .detach();
}

/// Entries `read-folder` returns at most: it runs on the main thread, and a
/// `stat` per entry adds up.
const MAX_FOLDER_ENTRIES: usize = 5_000;

pub fn read_folder(host: &mut HostState, path: &str) -> Result<Vec<t::FolderEntry>, String> {
    gate(host, true)?;
    list_folder(Path::new(path)).map_err(|err| format!("{path}: {err}"))
}

/// One folder's entries: folders first, then files, by name (ignoring case).
/// What the gitignore-aware walker leaves out is marked `ignored`.
fn list_folder(dir: &Path) -> io::Result<Vec<t::FolderEntry>> {
    let meta = std::fs::metadata(dir)?;
    if !meta.is_dir() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a folder"));
    }
    let kept: std::collections::HashSet<std::ffi::OsString> = ignore::WalkBuilder::new(dir)
        .max_depth(Some(1))
        .hidden(false)
        .build()
        .flatten()
        .filter(|e| e.depth() == 1)
        .map(|e| e.file_name().to_owned())
        .collect();
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)?.take(MAX_FOLDER_ENTRIES) {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name();
        // Follow links (a link to a folder is a folder); a dangling one is a file.
        let Ok(meta) = std::fs::metadata(entry.path()).or_else(|_| entry.metadata()) else {
            continue;
        };
        let modified = meta
            .modified()
            .ok()
            .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        out.push(t::FolderEntry {
            ignored: name == ".git" || !kept.contains(&name),
            name: name.to_string_lossy().into_owned(),
            is_dir: meta.is_dir(),
            size: if meta.is_dir() { 0 } else { meta.len() },
            modified,
        });
    }
    out.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(out)
}

pub fn info(host: &mut HostState, handle: u32) -> Option<t::FileInfo> {
    gate(host, false).ok()?;
    let info = get(&host.plugin_id, handle)?.info();
    Some(t::FileInfo {
        path: crate::plugins::paths::PluginPath::plugin_path(info.path.as_path()),
        size: info.size,
        lines: info.lines,
        indexed: info.indexed,
        done: info.done,
        binary: info.binary,
        error: info.error,
    })
}

pub fn lines(
    host: &mut HostState,
    handle: u32,
    start: u64,
    count: u32,
    max_line_bytes: u32,
) -> Vec<String> {
    if gate(host, false).is_err() {
        return Vec::new();
    }
    let Some(file) = get(&host.plugin_id, handle) else {
        return Vec::new();
    };
    // Keep one call's answer to a sane size.
    let count = (count as usize).min(10_000);
    let max = (max_line_bytes as usize).clamp(1, 1 << 20);
    file.lines(start, count, max)
}

pub fn scroll(host: &mut HostState, handle: u32, line: u64) {
    if gate(host, false).is_ok() {
        host.effects.push(Effect::FileViewScroll(handle, line));
    }
}

pub fn find(host: &mut HostState, handle: u32, query: &str, case_sensitive: bool) {
    if gate(host, false).is_ok()
        && let Some(file) = get(&host.plugin_id, handle)
    {
        file.find(query, case_sensitive);
        if crate::plugins::registry::remote_origin().is_none() {
            drafts::find(&draft_key(&host.plugin_id, &file), query, case_sensitive, host.app());
        }
    }
}

/// The search the plugin's view of `file` shows: its draft's, if it has one
/// (a remote view reads the disk).
fn find_of(host: &HostState, file: &TextFile) -> Option<Arc<Find>> {
    let key = draft_key(&host.plugin_id, file);
    let local = crate::plugins::registry::remote_origin().is_none();
    if local && drafts::exists(&key, host.app()) {
        return drafts::current_find(&key, host.app());
    }
    file.current_find()
}

/// `file-edit`: let the plugin's views of `handle` edit it.
pub fn edit(host: &mut HostState, handle: u32) -> Result<(), String> {
    gate(host, false)?;
    let file = get(&host.plugin_id, handle).ok_or("That file isn't open.")?;
    file.editable()?;
    file.edit.store(true, Ordering::Relaxed);
    Ok(())
}

pub fn edit_state(host: &mut HostState, handle: u32) -> Option<t::FileEditInfo> {
    gate(host, false).ok()?;
    let file = get(&host.plugin_id, handle)?;
    drafts::info(&draft_key(&host.plugin_id, &file), host.app()).map(Into::into)
}

/// `file-save`: start saving the draft of `handle`'s file.
pub fn save(host: &mut HostState, handle: u32) -> Result<(), String> {
    crate::processes::grants::gate(host, crate::plugins::fs::WRITE, "write files", true)?;
    let file = get(&host.plugin_id, handle).ok_or("That file isn't open.")?;
    if drafts::get(&draft_key(&host.plugin_id, &file), host.app()).is_none() {
        return Err("There are no changes to save.".into());
    }
    host.effects.push(Effect::FileSave(handle));
    Ok(())
}

pub fn edit_resolve(host: &mut HostState, handle: u32, keep: bool) {
    if gate(host, false).is_ok() && get(&host.plugin_id, handle).is_some() {
        host.effects.push(Effect::FileEditResolve(handle, keep));
    }
}

/// `FileSave`, with the app.
pub fn apply_save(plugin: &str, handle: u32, cx: &mut gpui::App) {
    let Some(file) = get(plugin, handle) else { return };
    if let Err(err) = drafts::save(&draft_key(plugin, &file), cx) {
        plugin_log!(plugin, "[files] {plugin}: {err}");
    }
}

/// `FileEditResolve`, with the app.
pub fn apply_resolve(plugin: &str, handle: u32, keep: bool, cx: &mut gpui::App) {
    if let Some(file) = get(plugin, handle) {
        drafts::resolve(&draft_key(plugin, &file), keep, cx);
    }
}

/// The file's search, and which match the cursor of the plugin's view is on.
pub fn find_state(host: &mut HostState, handle: u32) -> Option<t::FileFindInfo> {
    gate(host, false).ok()?;
    let file = get(&host.plugin_id, handle)?;
    let find = find_of(host, &file)?;
    let cursor = cursor_of(host, handle, &file);
    let info = find.info();
    Some(t::FileFindInfo {
        query: info.query,
        case_sensitive: info.case_sensitive,
        matches: info.matches,
        current: cursor.and_then(|line| find.index_of(line)),
        scanned: info.scanned,
        done: info.done,
        capped: info.capped,
    })
}

/// The next match from the cursor of the plugin's view of the file; the
/// view's cursor moves there once this call returns.
pub fn find_next(host: &mut HostState, handle: u32, forward: bool) -> Option<u64> {
    gate(host, false).ok()?;
    let file = get(&host.plugin_id, handle)?;
    let find = find_of(host, &file)?;
    let line = find.next(cursor_of(host, handle, &file), forward)?;
    cursor_moves(&file, line, host.app());
    host.effects.push(Effect::FileViewReveal(handle, line));
    Some(line)
}

/// The cursor of the plugin's view of `file` moves to `line`: a remote
/// view's own (the call is on its behalf), else this computer's views'.
fn cursor_moves(file: &TextFile, line: u64, cx: &gpui::App) {
    match crate::plugins::registry::remote_origin() {
        Some(remote) => {
            let live = |key| crate::remote::views::mount_live(key, cx);
            file.set_remote_cursor(mount_key(&remote), line, live);
        }
        None => *file.pending_cursor.lock().unwrap() = Some(line),
    }
}

/// Where the cursor of the plugin's view of `file` is, or is about to be:
/// for a remote view (the call is on its behalf), that view's own.
fn cursor_of(host: &HostState, handle: u32, file: &TextFile) -> Option<u64> {
    if let Some(remote) = crate::plugins::registry::remote_origin() {
        return file.remote_cursor(mount_key(&remote));
    }
    let pending = *file.pending_cursor.lock().unwrap();
    pending.or_else(|| crate::ui::file_view::state(&host.plugin_id, handle, host.app())?.cursor)
}

pub fn close(host: &mut HostState, handle: u32) {
    let file = registry()
        .files
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&(host.plugin_id.clone(), handle));
    if let Some(file) = file {
        file.cancel();
    }
}

#[cfg(test)]
mod tests {
    use std::{fmt::Write as _, io::Write as _, time::Duration};

    use super::*;

    fn temp(name: &str, contents: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hal-textfiles-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::File::create(&path).unwrap().write_all(contents).unwrap();
        path
    }

    #[test]
    fn each_remote_view_finds_from_its_own_cursor() {
        use crate::plugins::{
            registry::{MountContext, PhoneOrigin, RemoteOrigin, as_remote},
            runtime::HostState,
        };
        let file = indexed(&temp("cursors.txt", b"a\nb\nc\n"));
        let view = |conn, view, id| RemoteOrigin {
            origin: PhoneOrigin { conn, view },
            mount: Some(MountContext { view_id: id, ..MountContext::default() }),
        };
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let host = HostState::new(Default::default(), cx as *mut gpui::App, None);
            let at =
                |origin: Option<RemoteOrigin>| as_remote(origin, || cursor_of(&host, 1, &file));
            // One computer's view goes to line 1,500.
            as_remote(Some(view(2, 1, 77)), || cursor_moves(&file, 1_500, cx));
            assert_eq!(at(Some(view(2, 1, 77))), Some(1_500));
            // Not another computer's, the same view mounted again, a phone's
            // or this computer's own.
            assert_eq!(at(Some(view(3, 1, 77))), None);
            assert_eq!(at(Some(view(2, 1, 78))), None);
            assert_eq!(
                at(Some(RemoteOrigin { origin: PhoneOrigin { conn: 2, view: 1 }, mount: None })),
                None
            );
            assert_eq!(at(None), None);
            // A move here stays here too.
            cursor_moves(&file, 10, cx);
            assert_eq!((at(None), at(Some(view(2, 1, 77)))), (Some(10), Some(1_500)));
        });
        // A file keeps a bounded few: at the cap, a live view's cursor is
        // never dropped for a new one's.
        file.remote_cursors.lock().unwrap().clear();
        let cap = MAX_REMOTE_CURSORS as u64;
        for id in 1..=cap {
            assert!(file.set_remote_cursor((9, 9, id), id, |_| true));
        }
        assert!(!file.set_remote_cursor((9, 9, 1_000), 5, |_| true), "every one live");
        assert_eq!(file.remote_cursor((9, 9, 1_000)), None);
        assert!((1..=cap).all(|id| file.remote_cursor((9, 9, id)) == Some(id)));
        // A live one still moves.
        assert!(file.set_remote_cursor((9, 9, 1), 42, |_| true));
        // Those of views gone make room; the live ones stay.
        let live = |(_, _, id): MountKey| id % 2 == 0;
        assert!(file.set_remote_cursor((9, 9, 1_000), 5, live));
        assert_eq!(file.remote_cursor((9, 9, 1_000)), Some(5));
        assert_eq!((file.remote_cursor((9, 9, 2)), file.remote_cursor((9, 9, 3))), (Some(2), None));
    }

    /// Opens `path` and waits until it's indexed and the index thread has
    /// bumped the version for it (it marks the index done a moment before).
    fn indexed(path: &Path) -> Arc<TextFile> {
        let file = TextFile::open(path).unwrap();
        eventually("indexing", || file.is_indexed() && file.version() > 0);
        file
    }

    fn searched(file: &Arc<TextFile>, query: &str, case_sensitive: bool) -> Arc<Find> {
        file.find(query, case_sensitive);
        let find = file.current_find().unwrap();
        for _ in 0..500 {
            if find.info().done {
                return find;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("searching didn't finish");
    }

    #[test]
    fn finds_matching_lines_once_each() {
        let mut text = String::new();
        for i in 0..1000 {
            let line = match i % 100 {
                7 => format!("{i} ERROR here, and error again\n"),
                42 => format!("{i} an error\n"),
                _ => format!("{i} fine\n"),
            };
            text += &line;
        }
        let file = indexed(&temp("find.txt", text.as_bytes()));
        let find = searched(&file, "error", false);
        let lines = (0..1000u64).filter(|i| matches!(i % 100, 7 | 42)).count();
        assert_eq!(find.info().matches, lines as u64);
        assert_eq!(find.index_of(42), Some(1));
        assert_eq!(find.index_of(43), None);
        assert_eq!(find.next(None, true), Some(7));
        assert_eq!(find.next(Some(7), true), Some(42));
        assert_eq!(find.next(Some(50), false), Some(42));
        assert_eq!(find.next(Some(942), true), Some(7));
        assert_eq!(find.next(Some(7), false), Some(942));
        // Case-sensitive: only the "ERROR" lines.
        let find = searched(&file, "ERROR", true);
        assert_eq!(find.info().matches, 10);
        assert_eq!(find.next(None, true), Some(7));
        // An empty query stops searching.
        file.find("", false);
        assert!(file.current_find().is_none());
    }

    /// Wait until `ok` holds (the watch checks every half second).
    fn eventually(what: &str, mut ok: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ok() {
            assert!(Instant::now() < deadline, "{what} didn't happen");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn follows_a_growing_file_and_starts_over_when_replaced() {
        let path = temp("grow.txt", b"one\ntw");
        let file = indexed(&path);
        assert_eq!(file.lines(0, 10, 100), ["one", "tw"]);
        searched(&file, "two", true);
        assert_eq!(file.current_find().unwrap().info().matches, 0);

        // Appended: the partial last line is finished, and new lines come.
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"o\nthree two\n")
            .unwrap();
        // The watcher wakes it in the app.
        file.wake();
        eventually("growth", || file.line_count() == 3 && file.is_indexed());
        assert_eq!(file.lines(0, 10, 100), ["one", "two", "three two"]);
        assert_eq!(file.info().size, 18);
        // The finished search carried on over the new lines.
        let find = file.current_find().unwrap();
        eventually("search", || find.info().done && find.info().matches == 2);
        assert_eq!(find.next(None, true), Some(1));

        // Replaced by a shorter file: start over.
        std::fs::write(&path, b"new\n").unwrap();
        file.wake();
        eventually("reopen", || file.line_count() == 1 && file.is_indexed());
        assert_eq!(file.lines(0, 10, 100), ["new"]);
        let find = file.current_find().unwrap();
        eventually("search again", || find.info().done);
        assert_eq!(find.info().matches, 0);
    }

    #[test]
    fn a_search_carries_on_over_a_file_that_was_empty() {
        let path = temp("grows-from-empty.txt", b"");
        let file = indexed(&path);
        let find = searched(&file, "boom", true);
        assert_eq!(find.info().matches, 0);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"ok\nboom\n")
            .unwrap();
        file.wake();
        eventually("search over new lines", || find.info().done && find.info().matches == 1);
        assert_eq!(find.next(None, true), Some(1));
    }

    fn append(path: &Path, bytes: &[u8]) {
        std::fs::OpenOptions::new().append(true).open(path).unwrap().write_all(bytes).unwrap();
    }

    #[test]
    fn looks_only_when_woken_and_while_it_keeps_changing() {
        let path = temp("woken.txt", b"one\n");
        let file = indexed(&path);
        // Not woken: nothing looks (no polling), however long it waits.
        append(&path, b"two\n");
        std::thread::sleep(SETTLE * 2);
        assert_eq!(file.line_count(), 1);
        // Woken: it looks, and finds the new line.
        file.wake();
        eventually("woken", || file.line_count() == 2 && file.is_indexed());
        // It changed, so it looks again by itself (a steady stream of writes
        // shows faster than the watcher hands them over). Nothing changed
        // since, so that look is a quiet one and stops it. (Appending a line
        // for that look to find raced it: a test slower than `SETTLE` missed
        // it.)
        eventually("a quiet look", || file.quiet_looks.load(Ordering::Relaxed) > 0);
        append(&path, b"three\n");
        std::thread::sleep(SETTLE * 2);
        assert_eq!(file.line_count(), 2);
        file.cancel();
    }

    #[test]
    fn says_when_it_changed_until_closed() {
        let path = temp("next-change.txt", b"one\n");
        let file = indexed(&path);
        let seen = file.version();
        let mut next = file.next_change(seen);
        assert_eq!(next.try_recv(), Ok(None));
        append(&path, b"two\n");
        file.wake();
        eventually("told", || next.try_recv() == Ok(Some(())));
        assert_eq!(file.line_count(), 2);
        // Asked after the change, about the version before it: told at once.
        assert_eq!(file.next_change(seen).try_recv(), Ok(Some(())));
        // Closed: waiting fails, now and later.
        let mut waiting = file.next_change(file.version());
        file.cancel();
        assert!(waiting.try_recv().is_err());
        assert!(file.next_change(file.version()).try_recv().is_err());
    }

    #[test]
    fn copies_a_range_within_a_budget() {
        let text = (0..600).fold(String::new(), |mut text, i| {
            let _ = write!(text, "line {i}\r\n");
            text
        });
        let file = indexed(&temp("copy.txt", text.as_bytes()));
        assert_eq!(file.copy_range(299, 301, 100, 1 << 20), "line 299\nline 300\nline 301");
        // Cut lines, and a budget that stops partway.
        assert_eq!(file.copy_range(0, 1, 4, 1 << 20), "line\nline");
        assert_eq!(file.copy_range(0, 599, 100, 20), "line 0\nline 1\nline 2");
        assert_eq!(file.copy_range(700, 800, 100, 100), "");
    }

    #[test]
    fn says_whether_a_file_can_be_edited() {
        let line = "x".repeat(usize::try_from(draft::MAX_LINE).unwrap());
        assert_eq!(
            indexed(&temp("edit-ok.txt", format!("a\n{line}\nb").as_bytes())).editable(),
            Ok(())
        );
        let long = indexed(&temp("edit-long.txt", format!("a\n{line}x\nb").as_bytes()));
        assert_eq!(long.editable().unwrap_err(), draft::LONG_LINE);
        assert_eq!(indexed(&temp("edit-bin.dat", b"a\0b")).editable().unwrap_err(), draft::BINARY);
        // A character cut by the end of an index chunk is UTF-8; a bad byte isn't.
        let mut text: Vec<u8> = b"abcdefghi\n".repeat(INDEX_CHUNK / 10);
        text.truncate(INDEX_CHUNK - 1);
        text.extend("é\n".as_bytes());
        assert_eq!(indexed(&temp("edit-cut.txt", &text)).editable(), Ok(()));
        text.extend(b"caf\xe9\n");
        assert_eq!(
            indexed(&temp("edit-latin1.txt", &text)).editable().unwrap_err(),
            draft::NOT_UTF8
        );
        assert_eq!(
            indexed(&temp("edit-half.txt", b"ab\xc3")).editable().unwrap_err(),
            draft::NOT_UTF8
        );
        // Exactly the size limit, and a byte more: text, then zeros (sparse,
        // so no disk space used), one long line.
        let big = temp("edit-max.txt", &b"0123456789abcde\n".repeat(1024));
        std::fs::File::options().write(true).open(&big).unwrap().set_len(draft::MAX_BYTES).unwrap();
        assert_eq!(indexed(&big).editable().unwrap_err(), draft::LONG_LINE);
        let big = temp("edit-max-1.txt", &b"0123456789abcde\n".repeat(1024));
        std::fs::File::options()
            .write(true)
            .open(&big)
            .unwrap()
            .set_len(draft::MAX_BYTES + 1)
            .unwrap();
        assert_eq!(indexed(&big).editable().unwrap_err(), draft::TOO_BIG);
        // The \r of a CRLF ending doesn't count toward the line's length.
        let crlf = indexed(&temp("edit-crlf.txt", format!("a\r\n{line}\r\nb").as_bytes()));
        assert_eq!(crlf.editable(), Ok(()));
        let crlf = indexed(&temp("edit-crlf-long.txt", format!("a\r\n{line}x\r\nb").as_bytes()));
        assert_eq!(crlf.editable().unwrap_err(), draft::LONG_LINE);
        // A load that failed says why, until the file is opened again.
        let refused = indexed(&temp("edit-refused.txt", b"ok"));
        *refused.refused.lock().unwrap() = Some("it changed".into());
        assert_eq!(refused.editable().unwrap_err(), "it changed");
        assert!(refused.reopen());
        assert_eq!(refused.editable(), Ok(()));
    }

    #[test]
    fn finds_matches_across_chunk_ends() {
        // A match straddling the end of the first chunk, on line 1.
        let mut text = vec![b'x'; FIND_CHUNK - 3];
        text.push(b'\n');
        text.extend_from_slice(b"needle\nlast\n");
        let file = indexed(&temp("chunks.txt", &text));
        let find = searched(&file, "needle", true);
        assert_eq!(find.next(None, true), Some(1));
        assert_eq!(find.info().matches, 1);
        assert_eq!(searched(&file, "last", true).next(None, true), Some(2));
    }

    #[test]
    fn reads_lines_across_checkpoints() {
        let text = (0..1000).fold(String::new(), |mut text, i| {
            let _ = writeln!(text, "line {i}");
            text
        });
        let file = indexed(&temp("many.txt", text.as_bytes()));
        assert_eq!(file.line_count(), 1000);
        assert_eq!(file.lines(0, 2, 100), ["line 0", "line 1"]);
        assert_eq!(file.lines(255, 3, 100), ["line 255", "line 256", "line 257"]);
        assert_eq!(file.lines(998, 10, 100), ["line 998", "line 999"]);
        assert!(file.lines(1000, 1, 100).is_empty());
        assert_eq!(file.block(3)[0], "line 768");
        assert_eq!(file.block(3).len(), 1000 - 768);
    }

    #[test]
    fn counts_a_last_line_without_a_break_and_strips_cr() {
        let file = indexed(&temp("crlf.txt", b"a\r\nb\r\nlast"));
        assert_eq!(file.line_count(), 3);
        assert_eq!(file.lines(0, 5, 100), ["a", "b", "last"]);
        assert_eq!(indexed(&temp("empty.txt", b"")).line_count(), 0);
    }

    #[test]
    fn cuts_long_lines_on_char_boundaries() {
        let long = format!("{}\nnext\n", "é".repeat(100));
        let file = indexed(&temp("long.txt", long.as_bytes()));
        let lines = file.lines(0, 2, 5);
        assert_eq!(lines, ["éé…", "next"]);
    }

    #[test]
    fn sniffs_binary_and_refuses_folders() {
        assert!(indexed(&temp("bin.dat", b"\x00\x01\x02")).info().binary);
        assert!(!indexed(&temp("text.txt", b"hi")).info().binary);
        let err = TextFile::open(&std::env::temp_dir()).err().unwrap().to_string();
        assert!(err.contains("not a regular file") && err.contains("folder"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn opens_symlinks_and_refuses_non_regular_files() {
        let dir = std::env::temp_dir().join(format!("hal-textfiles-types-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let target = dir.join("real.txt");
        std::fs::write(&target, b"alpha\nbeta\n").unwrap();
        let link = dir.join("link.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let opened = indexed(&link);
        assert_eq!(opened.lines(0, 10, 100), ["alpha", "beta"]);
        opened.cancel();

        let sub = dir.join("sub");
        std::fs::create_dir(&sub).unwrap();
        let dir_link = dir.join("sub-link");
        std::os::unix::fs::symlink(&sub, &dir_link).unwrap();
        let err = TextFile::open(&dir_link).err().unwrap().to_string();
        assert!(err.contains("folder"), "{err}");

        // A FIFO with no writer would block File::open forever if not refused first.
        let fifo = dir.join("pipe");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        let err = TextFile::open(&fifo).err().unwrap().to_string();
        assert!(err.contains("FIFO"), "{err}");

        let err = TextFile::open(Path::new("/dev/null")).err().unwrap().to_string();
        assert!(err.contains("device"), "{err}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod folder_tests {
    use super::list_folder;

    #[test]
    fn lists_folders_first_and_marks_ignored() {
        let dir = std::env::temp_dir().join(format!("hal-read-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::write(dir.join(".gitignore"), "target/\n*.log\n").unwrap();
        std::fs::write(dir.join("b.txt"), "hi").unwrap();
        std::fs::write(dir.join("a.log"), "x").unwrap();
        let entries = list_folder(&dir).unwrap();
        let names: Vec<(&str, bool, bool)> =
            entries.iter().map(|e| (e.name.as_str(), e.is_dir, e.ignored)).collect();
        assert_eq!(
            names,
            [
                (".git", true, true),
                ("src", true, false),
                ("target", true, true),
                (".gitignore", false, false),
                ("a.log", false, true),
                ("b.txt", false, false),
            ]
        );
        assert_eq!(entries[5].size, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn follows_folder_symlinks_and_refuses_non_folders() {
        let dir =
            std::env::temp_dir().join(format!("hal-read-folder-types-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("real")).unwrap();
        let file = dir.join("real/file.txt");
        std::fs::write(&file, "hi").unwrap();

        let err = list_folder(&file).unwrap_err().to_string();
        assert!(err.contains("not a folder"), "{err}");

        #[cfg(unix)]
        {
            let dir_link = dir.join("real-link");
            std::os::unix::fs::symlink(dir.join("real"), &dir_link).unwrap();
            let entries = list_folder(&dir_link).unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].name, "file.txt");

            let file_link = dir.join("file-link");
            std::os::unix::fs::symlink(&file, &file_link).unwrap();
            let err = list_folder(&file_link).unwrap_err().to_string();
            assert!(err.contains("not a folder"), "{err}");

            let fifo = dir.join("real/pipe");
            assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
            let err = list_folder(&fifo).unwrap_err().to_string();
            assert!(err.contains("not a folder"), "{err}");

            // Listing a folder that contains a FIFO succeeds without blocking.
            let entries = list_folder(&dir.join("real")).unwrap();
            assert!(entries.iter().any(|e| e.name == "pipe"));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
