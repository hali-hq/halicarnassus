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
//! - A phone gets web pictures through the Mac ([`for_phone`]), from the
//!   same downloads: its request waits on a thread of its own until the
//!   fetch ends. SVG, which phones don't decode, goes as a PNG.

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

/// The fetch of `url` under way, starting it unless it's done (or failed
/// less than [`RETRY`] ago): None when [`outcome`] has its outcome.
fn begin(url: &str) -> Option<Shared<oneshot::Receiver<Outcome>>> {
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
}

impl Watch {
    fn new(url: &str, cx: &mut Context<Self>) -> Self {
        let Some(rx) = begin(url) else { return Self { _wait: Task::ready(()) } };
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
                let _slot = Slot::take(&RUNNING, MAX_FETCHES);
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

/// How many pixels a phone gets per point of an SVG: phones' screens are 2×
/// to 3.5×, and a badge's text should be sharp.
const PHONE_SCALE: f32 = 3.;
/// The longest side of an SVG drawn for a phone, in pixels.
const PHONE_MAX_SIDE: f32 = 2048.;
/// SVGs drawn for phones at once: drawing one is a few hundred ms of CPU
/// at worst, and a page of badges shouldn't take every core.
const MAX_DRAWS: usize = 2;

/// A web picture as a phone draws it.
pub struct ForPhone {
    pub media_type: &'static str,
    pub bytes: Vec<u8>,
    /// Pixels per point, when it isn't 1 (SVG drawn at [`PHONE_SCALE`]).
    pub scale: Option<f32>,
}

/// The picture at `url` for a phone: downloaded first if it isn't yet
/// (with the same limits, and the same cache, as the Mac's own markdown).
/// PNG, JPEG, GIF and WebP go as they are; SVG is drawn to a PNG, kept
/// beside the download so it's drawn once. `max_bytes` is the most it may
/// send; `reserve` is called with its size before it's read, and its error
/// ends it. Blocks, for as long as the download takes: call it on a thread
/// of its own.
pub fn for_phone(
    url: &str,
    max_bytes: u64,
    reserve: impl FnOnce(u64) -> Result<(), String>,
) -> Result<ForPhone, String> {
    if let Some(rx) = begin(url) {
        // Err: the fetch thread went without an outcome (it records one
        // before it sends, so this doesn't happen).
        futures::executor::block_on(rx).ok();
    }
    let fetched = match outcome(url) {
        Some(Ok(fetched)) => fetched,
        Some(Err(err)) => return Err(format!("The computer couldn't fetch the image: {err}")),
        None => return Err("The computer couldn't fetch the image.".into()),
    };
    let too_big = || Err("That image is too big to send.".to_owned());
    let len =
        std::fs::metadata(&fetched.path).map_err(|err| format!("Couldn't read it: {err}"))?.len();
    if len > max_bytes {
        return too_big();
    }
    let read = |path: &Path| std::fs::read(path).map_err(|err| format!("Couldn't read it: {err}"));
    let format = std::fs::File::open(&fetched.path).ok().and_then(|mut file| {
        let mut head = [0u8; 64];
        let n = file.read(&mut head).ok()?;
        image::guess_format(&head[..n]).ok()
    });
    // Only pictures `natural_size` can measure are saved: the bitmaps this
    // build decodes (PNG, JPEG, GIF, WebP), which phones decode too, and
    // SVG, which has no signature `guess_format` knows.
    let media_type = match format {
        Some(image::ImageFormat::Png) => "image/png",
        Some(image::ImageFormat::Jpeg) => "image/jpeg",
        Some(image::ImageFormat::Gif) => "image/gif",
        Some(image::ImageFormat::WebP) => "image/webp",
        Some(other) => {
            return Err(format!("The computer can't send a {} picture.", other.to_mime_type()));
        }
        None => {
            let (png, scale) = phone_png(&read(&fetched.path)?, &fetched)?;
            let len = u64::try_from(png.len()).unwrap_or(u64::MAX);
            if len > max_bytes {
                return too_big();
            }
            reserve(len)?;
            return Ok(ForPhone { media_type: "image/png", bytes: png, scale: Some(scale) });
        }
    };
    reserve(len)?;
    Ok(ForPhone { media_type, bytes: read(&fetched.path)?, scale: None })
}

/// The PNG a phone gets for `svg` (downloaded as `fetched`), and its scale:
/// the one drawn before, beside the download (named by a hash of the SVG,
/// so a changed picture is drawn again, and pruned with the downloads),
/// else drawn now, at most [`MAX_DRAWS`] at a time, and kept.
fn phone_png(svg: &[u8], fetched: &Fetched) -> Result<(Vec<u8>, f32), String> {
    let path = fetched.path.with_file_name(format!("{:016x}.phone.png", fnv1a(svg)));
    let scale_of = |png: &[u8]| -> Option<f32> {
        let (width, _) =
            image::ImageReader::with_format(io::Cursor::new(png), image::ImageFormat::Png)
                .into_dimensions()
                .ok()?;
        #[expect(clippy::cast_precision_loss, reason = "at most PHONE_MAX_SIDE")]
        let scale = width as f32 / f32::from(fetched.size.width);
        (scale.is_finite() && scale > 0.).then_some(scale)
    };
    if let Ok(png) = std::fs::read(&path)
        && let Some(scale) = scale_of(&png)
    {
        // Mark it used, so pruning keeps it (no harm if that fails).
        if let Ok(file) = std::fs::File::options().append(true).open(&path) {
            file.set_modified(SystemTime::now()).ok();
        }
        return Ok((png, scale));
    }
    let (png, scale) = {
        let _slot = Slot::take(&DRAWING, MAX_DRAWS);
        svg_to_png(svg)?
    };
    // Best effort: drawn again next time otherwise.
    let partial = path.with_extension(format!("part-{}", std::process::id()));
    if std::fs::write(&partial, &png).and_then(|()| std::fs::rename(&partial, &path)).is_err() {
        std::fs::remove_file(&partial).ok();
    }
    Ok((png, scale))
}

/// `svg` drawn to a PNG at [`PHONE_SCALE`] (less, if that's past
/// [`PHONE_MAX_SIDE`]), and the scale it was drawn at.
fn svg_to_png(svg: &[u8]) -> Result<(Vec<u8>, f32), String> {
    use resvg::{tiny_skia, usvg};
    let options = usvg::Options {
        fontdb: std::sync::Arc::clone(crate::plugins::vector_export::fontdb()),
        ..Default::default()
    };
    let tree = usvg::Tree::from_data(svg, &options)
        .map_err(|err| format!("That picture can't be read: {err}"))?;
    let size = tree.size();
    let longest = size.width().max(size.height());
    let scale = PHONE_SCALE.min(PHONE_MAX_SIDE / longest);
    let (width, height) = ((size.width() * scale).ceil(), (size.height() * scale).ceil());
    if !(width.is_finite() && height.is_finite() && width >= 1. && height >= 1.) {
        return Err("That picture has no size.".into());
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "finite, at least 1 and at most PHONE_MAX_SIDE just above"
    )]
    let mut pixmap = tiny_skia::Pixmap::new(width as u32, height as u32)
        .ok_or("Couldn't make room to draw it.")?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    let png = pixmap.encode_png().map_err(|err| format!("Couldn't encode it: {err}"))?;
    Ok((png, scale))
}

/// A slot of a limited kind of work (fetches, SVG drawing), held while it
/// runs.
struct Slot(&'static Gate);

type Gate = (Mutex<usize>, Condvar);

/// Fetches running ([`MAX_FETCHES`] at most).
static RUNNING: Gate = (Mutex::new(0), Condvar::new());
/// SVGs being drawn for phones ([`MAX_DRAWS`] at most).
static DRAWING: Gate = (Mutex::new(0), Condvar::new());

impl Slot {
    /// Wait until fewer than `max` hold one of `gate`'s slots, and take one.
    fn take(gate: &'static Gate, max: usize) -> Self {
        let (count, freed) = gate;
        let mut count = count.lock().unwrap_or_else(PoisonError::into_inner);
        while *count >= max {
            count = freed.wait(count).unwrap_or_else(PoisonError::into_inner);
        }
        *count += 1;
        Self(gate)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let (count, freed) = self.0;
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
    fn svg_goes_to_phones_as_a_sharp_png() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="38" height="20"><rect width="38" height="20" fill="red"/></svg>"#;
        let (png, scale) = svg_to_png(svg).unwrap();
        assert_eq!(scale, PHONE_SCALE);
        let decoded = image::load_from_memory(&png).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (114, 60));
        let huge = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8000" height="10"></svg>"#;
        let (png, scale) = svg_to_png(huge).unwrap();
        assert!(scale < 1.);
        assert_eq!(image::load_from_memory(&png).unwrap().width(), 2048);
        assert!(svg_to_png(b"not a picture").is_err());
    }

    #[test]
    fn svg_is_drawn_once_and_kept_beside_its_download() {
        let dir = std::env::temp_dir().join(format!("remote-images-phone-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="5"></svg>"#;
        let fetched =
            Fetched { path: dir.join("0123"), size: Size { width: px(10.), height: px(5.) } };
        let (png, scale) = phone_png(svg, &fetched).unwrap();
        assert_eq!(scale, PHONE_SCALE);
        let kept = dir.join(format!("{:016x}.phone.png", fnv1a(svg)));
        assert_eq!(std::fs::read(&kept).unwrap(), png);
        assert_eq!(phone_png(svg, &fetched).unwrap(), (png, scale), "read back");
        std::fs::remove_dir_all(&dir).unwrap();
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
