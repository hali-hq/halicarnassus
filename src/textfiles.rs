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
//! Handles belong to the plugin id, like processes, so they survive hot
//! reloads. Plugins need the "read-files" capability (see
//! `crate::processes::grants`), checked in [`gate`].

use std::{
    collections::HashMap,
    fs::File,
    io,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
};

use crate::plugins::runtime::{Effect, HostState, t};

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

// ---- One file ------------------------------------------------------------------------

pub struct TextFile {
    path: PathBuf,
    file: File,
    size: u64,
    binary: bool,
    index: Mutex<Index>,
    cancel: AtomicBool,
    cache: Mutex<BlockCache>,
}

#[derive(Default)]
struct Index {
    /// `checkpoints[k]` is the byte offset where line `k * STRIDE` starts.
    checkpoints: Vec<u64>,
    /// Complete lines so far; the unterminated last line is added when done.
    lines: u64,
    scanned: u64,
    done: bool,
    error: Option<String>,
}

#[derive(Default)]
struct BlockCache {
    /// (block number, lines), most recently used last.
    blocks: Vec<(u64, Arc<Vec<String>>)>,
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
        let file = File::open(path)?;
        let meta = file.metadata()?;
        if meta.is_dir() {
            return Err(io::Error::other("That's a folder."));
        }
        let size = meta.len();
        let mut sniff = vec![0; SNIFF.min(size as usize)];
        let n = read_full(&file, &mut sniff, 0)?;
        let binary = sniff[..n].contains(&0);
        let text = Arc::new(TextFile {
            path: path.to_owned(),
            file,
            size,
            binary,
            index: Mutex::new(Index {
                checkpoints: vec![0],
                ..Index::default()
            }),
            cancel: AtomicBool::new(false),
            cache: Mutex::new(BlockCache::default()),
        });
        let worker = text.clone();
        std::thread::Builder::new()
            .name("textfile-index".into())
            .spawn(move || worker.build_index())?;
        Ok(text)
    }

    pub fn info(&self) -> Info {
        let index = self.index.lock().unwrap();
        Info {
            path: self.path.clone(),
            size: self.size,
            lines: index.lines,
            indexed: index.scanned,
            done: index.done,
            binary: self.binary,
            error: index.error.clone(),
        }
    }

    /// Lines available so far (grows while indexing).
    pub fn line_count(&self) -> u64 {
        self.index.lock().unwrap().lines
    }

    pub fn is_indexed(&self) -> bool {
        self.index.lock().unwrap().done
    }

    /// Stop indexing (the file was closed).
    fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    fn build_index(&self) {
        let mut buf = vec![0; INDEX_CHUNK];
        let mut offset = 0u64;
        let mut lines = 0u64;
        let mut last_byte = b'\n';
        let mut fresh = Vec::new();
        while offset < self.size {
            if self.cancel.load(Ordering::Relaxed) {
                return;
            }
            let want = INDEX_CHUNK.min((self.size - offset) as usize);
            let n = match read_full(&self.file, &mut buf[..want], offset) {
                Ok(n) if n == want => n,
                Ok(_) => return self.fail("The file got shorter while it was being read."),
                Err(err) => return self.fail(&err.to_string()),
            };
            for pos in memchr::memchr_iter(b'\n', &buf[..n]) {
                lines += 1;
                if lines.is_multiple_of(STRIDE) {
                    fresh.push(offset + pos as u64 + 1);
                }
            }
            last_byte = buf[n - 1];
            offset += n as u64;
            let mut index = self.index.lock().unwrap();
            index.checkpoints.append(&mut fresh);
            index.lines = lines;
            index.scanned = offset;
        }
        let mut index = self.index.lock().unwrap();
        if self.size > 0 && last_byte != b'\n' {
            index.lines += 1;
        }
        index.done = true;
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
        let mut reader = LineReader::new(&self.file, from, self.size);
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

    /// Block `n` (lines `n * STRIDE ..`) decoded for display, cached. Only
    /// complete blocks are cached, so a block at the indexing frontier is
    /// read again once more of it is known.
    pub fn block(&self, n: u64) -> Arc<Vec<String>> {
        let mut cache = self.cache.lock().unwrap();
        if let Some(ix) = cache.blocks.iter().position(|(b, _)| *b == n) {
            let entry = cache.blocks.remove(ix);
            let lines = entry.1.clone();
            cache.blocks.push(entry);
            return lines;
        }
        drop(cache);
        let lines = Arc::new(self.lines(n * STRIDE, STRIDE as usize, VIEW_LINE_BYTES));
        let (available, done) = {
            let index = self.index.lock().unwrap();
            (index.lines, index.done)
        };
        if done || (n + 1) * STRIDE <= available {
            let mut cache = self.cache.lock().unwrap();
            if cache.blocks.len() >= CACHED_BLOCKS {
                cache.blocks.remove(0);
            }
            cache.blocks.push((n, lines.clone()));
        }
        lines
    }
}

/// `read_at` until `buf` is full or the file ends. Returns the bytes read.
fn read_full(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read_at(&mut buf[filled..], offset + filled as u64) {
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
        LineReader {
            file,
            buf_at: from,
            buf: Vec::new(),
            pos: 0,
            end,
        }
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

/// A plugin's open file, for the native view.
pub fn get(plugin: &str, handle: u32) -> Option<Arc<TextFile>> {
    registry()
        .files
        .lock()
        .unwrap()
        .get(&(plugin.to_owned(), handle))
        .cloned()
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
    let file = TextFile::open(Path::new(path)).map_err(|err| format!("{path}: {err}"))?;
    let handle = registry().next.fetch_add(1, Ordering::Relaxed) + 1;
    registry()
        .files
        .lock()
        .unwrap()
        .insert((host.plugin_id.clone(), handle), file);
    Ok(handle)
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
        let Ok(meta) = std::fs::metadata(entry.path()).or_else(|_| entry.metadata()) else { continue };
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
    out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(out)
}

pub fn info(host: &mut HostState, handle: u32) -> Option<t::FileInfo> {
    gate(host, false).ok()?;
    let info = get(&host.plugin_id, handle)?.info();
    Some(t::FileInfo {
        path: info.path.to_string_lossy().into_owned(),
        size: info.size,
        lines: info.lines,
        indexed: info.indexed,
        done: info.done,
        binary: info.binary,
        error: info.error,
    })
}

pub fn lines(host: &mut HostState, handle: u32, start: u64, count: u32, max_line_bytes: u32) -> Vec<String> {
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

pub fn close(host: &mut HostState, handle: u32) {
    if let Some(file) = registry()
        .files
        .lock()
        .unwrap()
        .remove(&(host.plugin_id.clone(), handle))
    {
        file.cancel();
    }
}

#[cfg(test)]
mod tests {
    use std::{io::Write as _, time::Duration};

    use super::*;

    fn temp(name: &str, contents: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hal-textfiles-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::File::create(&path).unwrap().write_all(contents).unwrap();
        path
    }

    fn indexed(path: &Path) -> Arc<TextFile> {
        let file = TextFile::open(path).unwrap();
        for _ in 0..500 {
            if file.is_indexed() {
                return file;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("indexing didn't finish");
    }

    #[test]
    fn reads_lines_across_checkpoints() {
        let text: String = (0..1000).map(|i| format!("line {i}\n")).collect();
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
        assert!(TextFile::open(&std::env::temp_dir()).is_err());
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
        let names: Vec<(&str, bool, bool)> = entries.iter().map(|e| (e.name.as_str(), e.is_dir, e.ignored)).collect();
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
}
