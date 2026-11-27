//! Downloads (`webview-downloads`). A link a page can't show (a file sent as
//! an attachment, a type WebKit doesn't display, a link with `download`)
//! becomes a `WKDownload`, saved to the Downloads folder under a name no file
//! there has. The plugin that opened the page lists, cancels, reveals and
//! forgets them; while any runs, its page's plugin hears about it a few times
//! a second.
//!
//! A download the page started without a click (a redirect to a file, a
//! script clicking a link) waits until the user allows it: its page's plugin
//! is asked (a "download" dialog, see `super::ask`), and may answer from
//! what the user said before about the site. Turned down, it's dropped.
//!
//! A finished download is quarantined as a web download, from its address
//! and the page's, so Gatekeeper checks an app or script in it before it
//! first opens (as it would one Safari downloaded).
//!
//! Like the pages, everything here happens on the main thread: WebKit's
//! callbacks queue an event or update the list, outside any GPUI context.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use block2::RcBlock;
use gpui::App;
use objc2::{
    DefinedClass as _, MainThreadMarker, MainThreadOnly, Message as _, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{
    NSArray, NSData, NSDictionary, NSError, NSHTTPURLResponse, NSProgressReporting as _, NSString,
    NSURL, NSURLQuarantinePropertiesKey, NSURLResponse,
};
use objc2_web_kit::{
    WKDownload, WKDownloadDelegate, WKNavigationResponse, WKNavigationResponsePolicy,
};

use super::{Event, PAGES, send};
use crate::plugins::runtime::wit::hal::plugin::host::WebviewDownload;

/// How often a running download's page hears about its progress.
const TICK: Duration = Duration::from_millis(250);

#[derive(Clone, PartialEq, Debug)]
enum State {
    Downloading,
    Done,
    Failed(String),
    Cancelled,
}

struct Download {
    plugin: String,
    page: u32,
    url: String,
    /// The address of the page (frame) it was started from.
    origin: String,
    /// Who started it, as a dialog names them ("example.com").
    site: String,
    /// It came from a click (WebKit's `isUserInitiated`).
    clicked: bool,
    /// Waiting for the user to allow it: not listed yet.
    asking: bool,
    /// Where it's saved, once WebKit asked.
    path: Option<PathBuf>,
    state: State,
    download: Retained<WKDownload>,
    /// The download's delegate (WebKit only keeps a weak reference to it).
    _delegate: Retained<DownloadDelegate>,
}

thread_local! {
    static DOWNLOADS: RefCell<BTreeMap<u32, Download>> = const { RefCell::new(BTreeMap::new()) };
    static NEXT: Cell<u32> = const { Cell::new(0) };
    /// A task is telling running downloads' pages about their progress.
    static TICKING: Cell<bool> = const { Cell::new(false) };
}

struct DelegateIvars {
    id: u32,
}

define_class!(
    /// A download's delegate: picks where it goes and notes how it ended.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "HalDownloadDelegate"]
    #[ivars = DelegateIvars]
    struct DownloadDelegate;

    unsafe impl NSObjectProtocol for DownloadDelegate {}

    unsafe impl WKDownloadDelegate for DownloadDelegate {
        #[unsafe(method(download:decideDestinationUsingResponse:suggestedFilename:completionHandler:))]
        fn decide_destination(
            &self,
            _download: &WKDownload,
            _response: &NSURLResponse,
            suggested: &NSString,
            done: &block2::DynBlock<dyn Fn(*mut NSURL)>,
        ) {
            let id = self.ivars().id;
            let suggested = suggested.to_string();
            let Some((page, site)) = to_ask(id) else {
                answer_destination(done, destination(id, &suggested));
                return;
            };
            // WebKit waits for `done` meanwhile.
            let done = done.copy();
            let message = safe_name(&suggested);
            super::ask(
                page,
                "download",
                &message,
                site,
                Box::new(move |allowed| {
                    let path = if allowed {
                        allow(id);
                        destination(id, &suggested)
                    } else {
                        drop_turned_down(id);
                        None
                    };
                    answer_destination(&done, path);
                }),
            );
        }

        #[unsafe(method(downloadDidFinish:))]
        fn did_finish(&self, _download: &WKDownload) {
            ended(self.ivars().id, State::Done);
        }

        #[unsafe(method(download:didFailWithError:resumeData:))]
        fn did_fail(&self, _download: &WKDownload, error: &NSError, _resume_data: Option<&NSData>) {
            let cancelled =
                error.code() == -999 && error.domain().to_string() == "NSURLErrorDomain";
            ended(
                self.ivars().id,
                if cancelled {
                    State::Cancelled
                } else {
                    State::Failed(error.localizedDescription().to_string())
                },
            );
        }
    }
);

/// Tell WebKit where a download goes; `None` cancels it.
fn answer_destination(done: &block2::DynBlock<dyn Fn(*mut NSURL)>, path: Option<PathBuf>) {
    match path {
        Some(path) => {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
            // WebKit keeps what it needs of the URL during the call.
            done.call((Retained::as_ptr(&url).cast_mut(),));
        }
        None => done.call((std::ptr::null_mut(),)),
    }
}

/// Download `id`'s page and site, if the user must allow it first (it
/// didn't come from a click): marked as waiting.
fn to_ask(id: u32) -> Option<(u32, String)> {
    DOWNLOADS.with_borrow_mut(|downloads| {
        let d = downloads.get_mut(&id).filter(|d| !d.clicked && d.state == State::Downloading)?;
        d.asking = true;
        Some((d.page, d.site.clone()))
    })
}

/// The user allowed download `id`: it's listed, and ticks, from now on.
fn allow(id: u32) {
    let page = DOWNLOADS.with_borrow_mut(|downloads| {
        let d = downloads.get_mut(&id)?;
        d.asking = false;
        Some(d.page)
    });
    if let Some(page) = page {
        send(Event::Download(page));
    }
}

/// The user turned download `id` down (or never answered): forget it. WebKit
/// cancels it once it hears there's nowhere to save it.
fn drop_turned_down(id: u32) {
    let removed = DOWNLOADS.with_borrow_mut(|downloads| downloads.remove(&id));
    // Dropped outside the borrow, with its delegate.
    drop(removed);
}

impl DownloadDelegate {
    fn new(mtm: MainThreadMarker, id: u32) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars { id });
        // SAFETY: NSObject's designated initializer, on a fresh allocation.
        unsafe { msg_send![super(this), init] }
    }
}

/// Whether a response the page got should be shown or saved: saved if WebKit
/// can't show its type, or the server sent it as an attachment.
pub(super) fn response_policy(response: &WKNavigationResponse) -> WKNavigationResponsePolicy {
    // SAFETY: a getter with no arguments on the live response WebKit passed,
    // on the main thread (where WebKit calls its delegates).
    let can_show = unsafe { response.canShowMIMEType() };
    // SAFETY: as above.
    let response = unsafe { response.response() };
    let attachment = response
        .downcast_ref::<NSHTTPURLResponse>()
        .and_then(|r| r.valueForHTTPHeaderField(&NSString::from_str("Content-Disposition")))
        .is_some_and(|v| is_attachment(&v.to_string()));
    if !can_show || attachment {
        WKNavigationResponsePolicy::Download
    } else {
        WKNavigationResponsePolicy::Allow
    }
}

/// A `Content-Disposition` that asks for the file to be saved.
fn is_attachment(disposition: &str) -> bool {
    disposition.split(';').next().is_some_and(|kind| kind.trim().eq_ignore_ascii_case("attachment"))
}

/// Page `page` started `download`: keep it, and be its delegate.
pub(super) fn start(mtm: MainThreadMarker, page: u32, download: &WKDownload) {
    // WebKit's callbacks may come while the pages are borrowed (a page being
    // set up), but a page starts no download then.
    let plugin = PAGES.with(|pages| {
        pages.try_borrow().ok().and_then(|pages| pages.get(&page).map(|p| p.plugin.clone()))
    });
    let Some(plugin) = plugin else {
        // Nobody to show it to: don't save what nobody can see.
        // SAFETY: a live download, on the main thread.
        unsafe { download.cancel(None) };
        return;
    };
    let id = NEXT.get().wrapping_add(1).max(1);
    NEXT.set(id);
    let delegate = DownloadDelegate::new(mtm, id);
    // SAFETY: the live download WebKit passed, on the main thread. The
    // property is weak: `delegate` is kept in the download's entry, and once
    // that's dropped the runtime clears WebKit's reference, so it never
    // points at a freed object.
    unsafe { download.setDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
    // SAFETY: a getter with no arguments on the live download, on the main thread.
    let url = unsafe { download.originalRequest() }
        .and_then(|r| r.URL())
        .and_then(|u| u.absoluteString())
        .map(|s| s.to_string())
        .unwrap_or_default();
    // SAFETY: a getter with no arguments on the live download, on the main thread.
    let frame = unsafe { download.originatingFrame() };
    // SAFETY: as above, on the frame it returned (retained).
    let origin = unsafe { frame.request() }
        .URL()
        .and_then(|u| u.absoluteString())
        .map(|s| s.to_string())
        .unwrap_or_default();
    let site = super::frame_origin(&frame);
    // SAFETY: a getter with no arguments on the live download, on the main
    // thread. (macOS 15.2 and later; before, every download counts as clicked,
    // as all were saved without asking.)
    let clicked = !download.respondsToSelector(objc2::sel!(isUserInitiated))
        || unsafe { download.isUserInitiated() };
    DOWNLOADS.with_borrow_mut(|downloads| {
        downloads.insert(
            id,
            Download {
                plugin,
                page,
                url,
                origin,
                site,
                clicked,
                asking: false,
                path: None,
                state: State::Downloading,
                download: download.retain(),
                _delegate: delegate,
            },
        )
    });
    send(Event::Download(page));
}

/// The plugin whose page `page` started downloads, if it did.
pub(super) fn plugin_of(page: u32) -> Option<String> {
    DOWNLOADS.with_borrow(|downloads| {
        downloads.values().find(|d| d.page == page).map(|d| d.plugin.clone())
    })
}

/// The folder downloads go to: `~/Downloads`, or `$HAL_DOWNLOADS_DIR` (for
/// tests, see `src/dev.rs`).
fn folder() -> PathBuf {
    if let Some(dir) = std::env::var_os("HAL_DOWNLOADS_DIR") {
        return PathBuf::from(dir);
    }
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join("Downloads")
}

/// Where download `id` goes, named after `suggested`: a path nothing is at,
/// and no other running download will use.
fn destination(id: u32, suggested: &str) -> Option<PathBuf> {
    let folder = folder();
    if let Err(err) = std::fs::create_dir_all(&folder) {
        log!("[webview] can't save downloads in {}: {err}", folder.display());
        fail(id, format!("Can't save to {}: {err}", folder.display()));
        return None;
    }
    let path = DOWNLOADS.with_borrow_mut(|downloads| {
        let taken: Vec<PathBuf> = downloads
            .values()
            .filter(|d| d.state == State::Downloading)
            .filter_map(|d| d.path.clone())
            .collect();
        // `symlink_metadata`, so a dangling link counts as there too.
        let path = unique_path(&folder, &safe_name(suggested), |p| {
            p.symlink_metadata().is_ok() || taken.iter().any(|t| t == p)
        });
        let download = downloads.get_mut(&id)?;
        download.path = Some(path.clone());
        Some((path, download.page))
    });
    let (path, page) = path?;
    send(Event::Changed(page));
    Some(path)
}

/// A file name from what the server or page suggested: no folders, no
/// hidden files.
fn safe_name(suggested: &str) -> String {
    let name: String = suggested
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .chars()
        .map(|c| if c == ':' || c.is_control() { '-' } else { c })
        .collect();
    let name = name.trim().trim_start_matches('.').trim();
    if name.is_empty() { "download".to_owned() } else { name.to_owned() }
}

/// `name` in `folder`, or `name 2`, `name 3`… (before the extension), the
/// first that isn't `taken`.
fn unique_path(folder: &Path, name: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let first = folder.join(name);
    if !taken(&first) {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, Some(ext)),
        _ => (name, None),
    };
    (2u32..)
        .map(|n| match ext {
            Some(ext) => folder.join(format!("{stem} {n}.{ext}")),
            None => folder.join(format!("{stem} {n}")),
        })
        .find(|p| !taken(p))
        .unwrap_or(first)
}

fn fail(id: u32, error: String) {
    DOWNLOADS.with_borrow_mut(|downloads| {
        if let Some(d) = downloads.get_mut(&id)
            && d.state == State::Downloading
        {
            d.state = State::Failed(error);
        }
    });
}

/// Download `id` ended. One that didn't finish leaves nothing behind (what
/// it saved is under a name only it used).
fn ended(id: u32, state: State) {
    let ended = DOWNLOADS.with_borrow_mut(|downloads| {
        let download = downloads.get_mut(&id)?;
        // A cancel (or a failure we noted) stands.
        if download.state == State::Downloading {
            download.state = state;
        }
        Some((
            download.page,
            download.state.clone(),
            download.path.clone(),
            download.url.clone(),
            download.origin.clone(),
        ))
    });
    let Some((page, state, path, url, origin)) = ended else {
        return;
    };
    if let Some(path) = path {
        if state == State::Done {
            quarantine(&path, &url, &origin);
        } else {
            remove_partial(&path);
        }
    }
    send(Event::Changed(page));
}

/// Mark the file at `path` as downloaded from `url` (on page `origin`) by
/// this app, as browsers do: Gatekeeper checks it before it first opens.
/// WebKit's own mark (it writes the file from a sandboxed process) names
/// neither. A failure is logged; the file stays.
fn quarantine(path: &Path, url: &str, origin: &str) {
    let text = |s: &str| -> Retained<AnyObject> { NSString::from_str(s).into() };
    // The addresses as URLs, the type these keys take. (On macOS 27 the
    // quarantine events database records neither, for any app; the type and
    // agent are what Gatekeeper goes by.)
    let address = |s: &str| -> Option<Retained<AnyObject>> {
        NSURL::URLWithString(&NSString::from_str(s)).map(Into::into)
    };
    let mut entries = vec![
        ("LSQuarantineType", text("LSQuarantineTypeWebDownload")),
        ("LSQuarantineAgentName", text("Halicarnassus")),
    ];
    entries.extend(address(url).map(|u| ("LSQuarantineDataURL", u)));
    entries.extend(address(origin).map(|u| ("LSQuarantineOriginURL", u)));
    let keys: Vec<Retained<NSString>> =
        entries.iter().map(|(k, _)| NSString::from_str(k)).collect();
    let keys: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
    let values: Vec<&AnyObject> = entries.iter().map(|(_, v)| &**v).collect();
    let properties = NSDictionary::from_slices(&keys, &values);
    let file = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    // SAFETY: the extern static is a constant NSString Foundation defines,
    // read on the main thread.
    let key = unsafe { NSURLQuarantinePropertiesKey };
    // SAFETY: the value is what this key takes, a dictionary of quarantine
    // properties (`LSQuarantine…` keys; strings, and URLs for the addresses),
    // set on a file URL.
    if let Err(err) = unsafe { file.setResourceValue_forKey_error(Some(&properties), key) } {
        log!(
            "[webview] couldn't quarantine the download {}: {}",
            path.display(),
            err.localizedDescription()
        );
    }
}

fn remove_partial(path: &Path) {
    if let Err(err) = std::fs::remove_file(path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        log!("[webview] couldn't remove the partial download {}: {err}", path.display());
    }
}

/// While any download runs, tell its page's plugin how it's getting on.
pub(super) fn tick(cx: &mut App) {
    if TICKING.replace(true) {
        return;
    }
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(TICK).await;
            let running: Vec<u32> = DOWNLOADS.with_borrow(|downloads| {
                downloads
                    .values()
                    // Not one waiting for the user: nothing moves meanwhile.
                    .filter(|d| d.state == State::Downloading && !d.asking)
                    .map(|d| d.page)
                    .collect()
            });
            if running.is_empty() {
                TICKING.set(false);
                break;
            }
            for page in running {
                send(Event::Changed(page));
            }
        }
    })
    .detach();
}

/// `webview-downloads`.
pub fn list(plugin: &str) -> Vec<WebviewDownload> {
    // Without the progress, which is read outside the borrow (NSProgress
    // may notify observers).
    let ours: Vec<(WebviewDownload, Retained<WKDownload>)> = DOWNLOADS.with_borrow(|downloads| {
        downloads
            .iter()
            .filter(|(_, d)| d.plugin == plugin && !d.asking)
            .map(|(id, d)| (d.info(*id), d.download.clone()))
            .collect()
    });
    ours.into_iter()
        .map(|(mut info, download)| {
            let progress = download.progress();
            info.received = u64::try_from(progress.completedUnitCount()).unwrap_or(0);
            info.total = u64::try_from(progress.totalUnitCount()).unwrap_or(0);
            info
        })
        .collect()
}

impl Download {
    /// As `webview-downloads` lists it, but for its progress.
    fn info(&self, id: u32) -> WebviewDownload {
        let (state, error) = match &self.state {
            State::Downloading => ("downloading", None),
            State::Done => ("done", None),
            State::Failed(err) => ("failed", Some(err.clone())),
            State::Cancelled => ("cancelled", None),
        };
        WebviewDownload {
            id,
            page: self.page,
            url: self.url.clone(),
            name: self
                .path
                .as_deref()
                .and_then(Path::file_name)
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            received: 0,
            total: 0,
            state: state.to_owned(),
            error,
        }
    }
}

/// `plugin`'s download `id`, if it's running: marked cancelled, for `stop`.
fn take_running(plugin: &str, id: u32) -> Option<(Retained<WKDownload>, Option<PathBuf>, u32)> {
    DOWNLOADS.with_borrow_mut(|downloads| {
        let d = downloads.get_mut(&id).filter(|d| d.plugin == plugin)?;
        if d.state != State::Downloading {
            return None;
        }
        d.state = State::Cancelled;
        Some((d.download.clone(), d.path.clone(), d.page))
    })
}

/// Cancel a download, and delete what it saved once WebKit has stopped.
fn stop(download: &WKDownload, path: Option<PathBuf>) {
    // Only touches the file system, so it's fine on whichever thread
    // WebKit calls it.
    let done = RcBlock::new(move |_resume_data: *mut NSData| {
        if let Some(path) = &path {
            remove_partial(path);
        }
    });
    // SAFETY: a live download, on the main thread; the block's type matches
    // `void (^)(NSData *)`, and WebKit copies it (it's 'static).
    unsafe { download.cancel(Some(&done)) };
}

/// `webview-download-cancel`.
pub fn cancel(plugin: &str, id: u32) {
    if let Some((download, path, page)) = take_running(plugin, id) {
        stop(&download, path);
        send(Event::Changed(page));
    }
}

/// `webview-download-forget`.
pub fn forget(plugin: &str, id: u32) {
    let running = take_running(plugin, id);
    let removed = DOWNLOADS.with_borrow_mut(|downloads| {
        if downloads.get(&id).is_some_and(|d| d.plugin == plugin) {
            downloads.remove(&id)
        } else {
            None
        }
    });
    if let Some((download, path, _)) = running {
        stop(&download, path);
    }
    if let Some(removed) = removed {
        send(Event::Changed(removed.page));
        // Dropped outside the borrow, with its delegate.
        drop(removed);
    }
}

/// `webview-download-reveal`: select the file in Finder.
pub fn reveal(plugin: &str, id: u32) {
    let path = DOWNLOADS.with_borrow(|downloads| {
        downloads.get(&id).filter(|d| d.plugin == plugin).and_then(|d| d.path.clone())
    });
    let Some(path) = path.filter(|p| p.exists()) else {
        return;
    };
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    NSWorkspace::sharedWorkspace()
        .activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[url]));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_kept_to_one_visible_file() {
        assert_eq!(safe_name("report.csv"), "report.csv");
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name("a\\b.txt"), "b.txt");
        assert_eq!(safe_name(".bashrc"), "bashrc");
        assert_eq!(safe_name("x:y.txt"), "x-y.txt");
        assert_eq!(safe_name(" .. "), "download");
        assert_eq!(safe_name(""), "download");
    }

    #[test]
    fn taken_names_get_a_number() {
        let folder = Path::new("/d");
        let taken = ["/d/a.csv", "/d/a 2.csv", "/d/notes"];
        let is_taken = |p: &Path| taken.iter().any(|t| Path::new(t) == p);
        assert_eq!(unique_path(folder, "b.csv", is_taken), Path::new("/d/b.csv"));
        assert_eq!(unique_path(folder, "a.csv", is_taken), Path::new("/d/a 3.csv"));
        assert_eq!(unique_path(folder, "notes", is_taken), Path::new("/d/notes 2"));
    }

    #[test]
    fn attachments() {
        assert!(is_attachment("attachment; filename=\"a.csv\""));
        assert!(is_attachment(" Attachment"));
        assert!(!is_attachment("inline; filename=a.pdf"));
        assert!(!is_attachment("attachments"));
    }
}
