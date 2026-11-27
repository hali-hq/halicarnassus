//! Pictures from the web, for markdown written for it (`web-markdown`): a
//! pull request's screenshots, a review bot's badges.
//!
//! - Each URL is fetched once per run (a failure again after [`RETRY`]),
//!   on a thread of its own (at most [`MAX_FETCHES`] at a time), with the
//!   app's public-only agent (`http::public_agent`: never this Mac or the
//!   local network, since someone else wrote the URL), into
//!   `<data dir>/remote-images/`, named by a hash of the URL. GPUI's loader
//!   then reads that file as it reads a local picture, so formats, SVG and
//!   the atlas work as they do for files.
//! - Only pictures are saved. One there from an earlier run is used without
//!   a request; the first fetch of a run deletes those unused for [`KEEP`].
//! - The fetch thread also reads the picture's natural size, so markdown can
//!   lay it out at that size (no wider than its column) before GPUI decodes
//!   it.
//! - The view that draws a picture hears when its fetch ends through an
//!   entity keyed to the picture, so only that view draws again.

use std::{
    collections::HashMap,
    io::{self, Read as _},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, LazyLock, Mutex, Once, PoisonError},
    time::{Duration, Instant, SystemTime},
};

use futures::{FutureExt as _, channel::oneshot, future::Shared};
use gpui::{
    App, Context, ImageCacheError, ImageCacheProvider as _, Img, Resource, SharedString, Size,
    Task, Window, img, px,
};

/// Fetches running at once: a page of pictures shouldn't open dozens of
/// connections.
const MAX_FETCHES: usize = 4;
/// Bigger downloads are dropped: no picture in a comment needs more.
const MAX_BYTES: u64 = 25 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);
/// How soon a failed fetch is tried again, when the picture is next shown.
const RETRY: Duration = Duration::from_secs(60);
/// How long an unused download stays on disk.
const KEEP: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// A downloaded picture: where it is, and its size in px.
#[derive(Clone, Debug, PartialEq)]
pub struct Fetched {
    pub path: PathBuf,
    pub size: Size<gpui::Pixels>,
}

type Outcome = Result<Fetched, Arc<str>>;

enum Entry {
    Pending(Shared<oneshot::Receiver<Outcome>>),
    /// When it ended: a failure is tried again after [`RETRY`].
    Done(Outcome, Instant),
}

static ENTRIES: LazyLock<Mutex<HashMap<String, Entry>>> = LazyLock::new(Default::default);

/// How the fetch of `url` ended, if it has. Cheap: a map lookup.
pub fn outcome(url: &str) -> Option<Outcome> {
    match ENTRIES.lock().unwrap_or_else(PoisonError::into_inner).get(url)? {
        Entry::Done(outcome, _) => Some(outcome.clone()),
        Entry::Pending(_) => None,
    }
}

/// The picture at `url`: nothing while it downloads, then the image (or
/// the element's fallback, if it couldn't be fetched or decoded). Starts
/// the download the first time it's laid out.
pub fn image(url: &str) -> Img {
    let key = SharedString::from(format!("remote-image:{url}"));
    let url = SharedString::from(url.to_owned());
    img(move |window: &mut Window, cx: &mut App| {
        // Kept while the picture is on screen; it redraws the view once the
        // download ends.
        window.use_keyed_state(key.clone(), cx, |_, cx| Watch::new(&url, cx));
        match outcome(&url)? {
            Ok(fetched) => {
                let resource = Resource::from(fetched.path);
                gpui::retain_all(key.clone()).provide(window, cx).load(&resource, window, cx)
            }
            Err(err) => Some(Err(ImageCacheError::Io(Arc::new(io::Error::other(err.to_string()))))),
        }
    })
}

struct Watch {
    _wait: Task<()>,
}

impl Watch {
    fn new(url: &str, cx: &mut Context<Self>) -> Self {
        let pending = {
            let mut entries = ENTRIES.lock().unwrap_or_else(PoisonError::into_inner);
            match entries.get(url) {
                Some(Entry::Pending(rx)) => Some(rx.clone()),
                Some(Entry::Done(Ok(_), _)) => None,
                Some(Entry::Done(Err(_), at)) if at.elapsed() < RETRY => None,
                // Never tried, or failed a while ago (the network may be back).
                Some(Entry::Done(..)) | None => {
                    let entry = start(url);
                    let rx = match &entry {
                        Entry::Pending(rx) => Some(rx.clone()),
                        Entry::Done(..) => None,
                    };
                    entries.insert(url.to_owned(), entry);
                    rx
                }
            }
        };
        let Some(rx) = pending else { return Self { _wait: Task::ready(()) } };
        let wait = cx.spawn(async move |this, cx| {
            // The outcome is in `ENTRIES` by now (`start` records it before
            // sending), so what was sent needn't be read here.
            let _outcome = rx.await;
            // Err: the picture left the screen while it downloaded.
            this.update(cx, |_, cx| cx.notify()).ok();
        });
        Self { _wait: wait }
    }
}

/// Fetch `url` on a thread of its own; its outcome goes in `ENTRIES` before
/// the receiver hears of it. Called with `ENTRIES` locked, so the thread
/// records its outcome after the caller records the pending entry.
fn start(url: &str) -> Entry {
    let (tx, rx) = oneshot::channel();
    let spawned = std::thread::Builder::new().name("remote-image".into()).spawn({
        let url = url.to_owned();
        move || {
            let outcome = {
                let _slot = Slot::take();
                std::panic::catch_unwind(|| fetch(&url))
                    .unwrap_or_else(|_| Err("the download crashed".into()))
            };
            if let Err(err) = &outcome {
                // Only the host: the rest of a URL can hold a signature.
                let host = url::Url::parse(&url).ok().and_then(|u| u.host_str().map(str::to_owned));
                log!("[remote-image] {}: {err}", host.as_deref().unwrap_or("?"));
            }
            ENTRIES
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(url, Entry::Done(outcome.clone(), Instant::now()));
            // Err: every view that waited has gone.
            tx.send(outcome).ok();
        }
    });
    match spawned {
        Ok(_) => Entry::Pending(rx.shared()),
        Err(err) => {
            Entry::Done(Err(format!("couldn't start the download: {err}").into()), Instant::now())
        }
    }
}

/// One of the [`MAX_FETCHES`] slots, held while a fetch runs.
struct Slot;

static RUNNING: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

impl Slot {
    fn take() -> Self {
        let (count, freed) = &RUNNING;
        let mut count = count.lock().unwrap_or_else(PoisonError::into_inner);
        while *count >= MAX_FETCHES {
            count = freed.wait(count).unwrap_or_else(PoisonError::into_inner);
        }
        *count += 1;
        Self
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let (count, freed) = &RUNNING;
        *count.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        freed.notify_one();
    }
}

fn cache_dir() -> PathBuf {
    crate::store::data_dir().join("remote-images")
}

/// The cached copy of `url`, downloading it if there isn't one.
fn fetch(url: &str) -> Outcome {
    let dir = cache_dir();
    static PRUNE: Once = Once::new();
    PRUNE.call_once(|| prune(&dir, KEEP));
    let path = dir.join(format!("{:016x}", fnv1a(url.as_bytes())));
    // Only pictures are saved, so a file that's there is one.
    if let Some(size) = std::fs::read(&path).ok().as_deref().and_then(natural_size) {
        // Mark it used, so pruning keeps it. If that fails, it's fetched
        // again in a month: no harm.
        if let Ok(file) = std::fs::File::options().append(true).open(&path) {
            file.set_modified(SystemTime::now()).ok();
        }
        return Ok(Fetched { path, size });
    }
    let bytes = download(url)?;
    let size = natural_size(&bytes).ok_or_else(|| Arc::<str>::from("not a picture"))?;
    std::fs::create_dir_all(&dir).map_err(|err| describe_io("save", &err))?;
    // Write beside it, then rename: a reader never sees half a file.
    let partial = path.with_extension(format!("part-{}", std::process::id()));
    std::fs::write(&partial, &bytes).and_then(|()| std::fs::rename(&partial, &path)).map_err(
        |err| {
            // Best effort: pruning removes it later otherwise.
            std::fs::remove_file(&partial).ok();
            describe_io("save", &err)
        },
    )?;
    Ok(Fetched { path, size })
}

fn download(url: &str) -> Result<Vec<u8>, Arc<str>> {
    let agent = crate::http::public_agent(TIMEOUT);
    let mut response = agent.get(url).call().map_err(|err| Arc::<str>::from(err.to_string()))?;
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| describe_io("download", &err))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("the picture is too big".into());
    }
    Ok(bytes)
}

fn describe_io(what: &str, err: &io::Error) -> Arc<str> {
    format!("couldn't {what} the picture: {err}").into()
}

/// The size GPUI draws `bytes` at when nothing sets one: its pixels for
/// bitmaps, its declared size for SVG.
fn natural_size(bytes: &[u8]) -> Option<Size<gpui::Pixels>> {
    let (width, height) = match image::guess_format(bytes) {
        Ok(format) => image::ImageReader::with_format(io::Cursor::new(bytes), format)
            .into_dimensions()
            .ok()
            .map(|(w, h)| (w as f32, h as f32))?,
        Err(_) => {
            let tree =
                resvg::usvg::Tree::from_data(bytes, &resvg::usvg::Options::default()).ok()?;
            (tree.size().width(), tree.size().height())
        }
    };
    (width > 0. && height > 0.).then(|| Size { width: px(width), height: px(height) })
}

/// Delete the downloads in `dir` that nothing used for `keep`.
fn prune(dir: &Path, keep: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|at| now.duration_since(at).ok())
            .is_some_and(|age| age > keep);
        if stale {
            // Best effort: it's tried again next run.
            std::fs::remove_file(entry.path()).ok();
        }
    }
}

/// A hash that stays the same across builds, so a cached file is found
/// again after an update.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &b| {
        (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_size_reads_bitmaps_and_svg() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="38" height="20"></svg>"#;
        assert_eq!(natural_size(svg), Some(Size { width: px(38.), height: px(20.) }));
        let mut png = Vec::new();
        image::RgbaImage::new(3, 2)
            .write_to(&mut io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        assert_eq!(natural_size(&png), Some(Size { width: px(3.), height: px(2.) }));
        assert_eq!(natural_size(b"<html>not found</html>"), None);
    }

    #[test]
    fn cache_names_are_stable() {
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn prune_keeps_recent_files() {
        let dir = std::env::temp_dir().join(format!("remote-images-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("old");
        let new = dir.join("new");
        std::fs::write(&old, b"x").unwrap();
        std::fs::write(&new, b"x").unwrap();
        let file = std::fs::File::options().append(true).open(&old).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(3600)).unwrap();
        prune(&dir, Duration::from_secs(60));
        assert!(!old.exists());
        assert!(new.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
