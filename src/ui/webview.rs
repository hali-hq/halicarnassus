//! Web pages in the window (`webview-*`): the system's WebKit, no bundled engine.
//!
//! GPUI draws the whole window into one Metal layer, so a page can't be one of
//! its elements. Each page is a `WKWebView` in a clipping holder view that sits
//! in GPUI's container view, just above GPUI's own view, over the node a plugin
//! put it on (`webview-show`). Its web content runs in WebKit's own processes,
//! so an idle page costs the app little, and macOS keeps the engine up to date.
//!
//! Every frame, the node's canvas puts the page where the node is ([`place`]),
//! and the root's last canvas ([`end_frame`]) hides the pages no node drew, or
//! all of them while something GPUI draws is over the app (a modal window, an
//! approval card), since nothing GPUI draws can cover a native view. The
//! exception is a page the modal's own panel shows (a video in a preview): it's
//! over the modal, not under it ([`Cover::AllBut`]). A covered page shows a
//! snapshot of itself instead, once WebKit has taken one.
//!
//! **The keyboard.** A page takes it when clicked (it becomes AppKit's first
//! responder); GPUI then focuses the view that drew it, so the app knows which
//! pane is active, and GPUI's ⌘-shortcuts still work: AppKit offers key
//! equivalents to GPUI's view first. Plain keys go to the page. A click
//! anywhere GPUI draws, or GPUI's focus moving to another view (⌘L, ⌘K…), hands
//! the keyboard back to GPUI's view. A page that had it when something covered
//! it (⌘K, Settings) gets it back once it's uncovered, if GPUI's focus went
//! back to its view.
//!
//! WebKit calls back on the main thread, outside any GPUI context: callbacks
//! only queue an [`Event`], which a task in the app handles (`init`).

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    ptr::NonNull,
    sync::Arc,
};

use block2::RcBlock;
use futures::{StreamExt as _, channel::mpsc, channel::oneshot};
use gpui::{App, Bounds, Pixels, RenderImage, Window};
use objc2::{
    AnyThread as _, DefinedClass as _, MainThreadMarker, MainThreadOnly, Message as _,
    define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject, Sel},
    sel,
};
use objc2_app_kit::{
    NSAppearanceCustomization as _, NSBitmapFormat, NSBitmapImageFileType, NSBitmapImageRep,
    NSEvent, NSEventModifierFlags, NSImage, NSResponder, NSView, NSWindowOrderingMode,
};
use objc2_core_graphics::{
    CGBitmapInfo, CGColorSpace, CGColorSpaceModel, CGDataProvider, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, CGImageComponentInfo, CGImagePixelFormatInfo,
};
use objc2_foundation::{
    NSArray, NSBundle, NSDictionary, NSError, NSJSONSerialization, NSJSONWritingOptions,
    NSKeyValueObservingOptions, NSObjectNSKeyValueObserverRegistration as _, NSPoint, NSRect,
    NSSize, NSString, NSURL, NSURLRequest, NSUUID,
};
use objc2_web_kit::{
    WKDownload, WKFindConfiguration, WKFindResult, WKFrameInfo, WKMediaCaptureType, WKNavigation,
    WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate, WKNavigationResponse,
    WKNavigationResponsePolicy, WKNavigationType, WKOpenPanelParameters, WKPermissionDecision,
    WKSecurityOrigin, WKSnapshotConfiguration, WKUIDelegate, WKWebView, WKWebViewConfiguration,
    WKWebsiteDataStore, WKWindowFeatures,
};

pub mod downloads;

use crate::plugins::runtime::{
    t,
    wit::hal::plugin::host::{WebviewDialogInfo, WebviewInfo},
};

/// The key paths of `WKWebView` that change what `webview-state` says.
const OBSERVED: [&str; 6] =
    ["title", "URL", "loading", "estimatedProgress", "canGoBack", "canGoForward"];

/// Something WebKit told us, for the app to act on (see [`init`]).
enum Event {
    /// Page `handle` changed: tell its plugin.
    Changed(u32),
    /// Page `handle` took the keyboard.
    Focused(u32),
    /// Page `handle` opened a JavaScript dialog: it gives up the keyboard,
    /// and its plugin is told.
    Dialog(u32),
    /// Page `handle` started a download: tell its plugin, and keep telling
    /// it while downloads run.
    Download(u32),
    /// Page `handle` wants `url` in a new window: open it in a new tab.
    NewWindow(u32, String),
    /// Page `handle` followed a link the browser can't show (mailto:…).
    External(String),
    /// A snapshot for a covered page arrived.
    Snapshot(u32, Arc<RenderImage>),
    /// A page wants files (`<input type=file>`): ask which.
    PickFiles { multiple: bool, directories: bool, reply: FilesReply },
    /// Mouse 4 (Back) or Mouse 5 (Forward) clicked on page `handle`.
    MouseNavigate { handle: u32, forward: bool },
}

/// WebKit's completion handler for an open panel. It's called exactly once:
/// with the files picked by [`FilesReply::answer`], or with none (cancelled)
/// when it's dropped unanswered, so a page is never left waiting. (WebKit
/// raises an Objective-C exception for a handler called twice, or released
/// uncalled, which would abort the app: `Option::take` and `Drop` rule both
/// out.) It's `!Send`, so it's only ever called on the main thread.
struct FilesReply(Option<RcBlock<dyn Fn(*mut NSArray<NSURL>)>>);

impl FilesReply {
    fn answer(mut self, paths: &[std::path::PathBuf]) {
        let Some(done) = self.0.take() else { return };
        if paths.is_empty() {
            done.call((std::ptr::null_mut(),));
            return;
        }
        let urls: Vec<Retained<NSURL>> = paths
            .iter()
            .map(|p| NSURL::fileURLWithPath(&NSString::from_str(&p.to_string_lossy())))
            .collect();
        let urls = NSArray::from_retained_slice(&urls);
        // WebKit takes what it needs from the array during the call.
        done.call((Retained::as_ptr(&urls).cast_mut(),));
    }
}

impl Drop for FilesReply {
    fn drop(&mut self) {
        if let Some(done) = self.0.take() {
            done.call((std::ptr::null_mut(),));
        }
    }
}

/// A JavaScript dialog a page waits on (`webview-dialog`), and WebKit's
/// completion handler for it.
struct Dialog {
    info: WebviewDialogInfo,
    reply: DialogReply,
}

/// WebKit's completion handler for a JavaScript dialog. It's called exactly
/// once: with the answer given to [`DialogReply::answer`], or as Cancel when
/// it's dropped unanswered (the page navigated or closed), so a page's
/// scripts are never left waiting. (As with [`FilesReply`], twice or never
/// would be an Objective-C exception.) It's called outside the borrow of
/// `PAGES`, in case WebKit calls back.
struct DialogReply(Option<DialogBlock>);

enum DialogBlock {
    Alert(RcBlock<dyn Fn()>),
    Confirm(RcBlock<dyn Fn(Bool)>),
    Prompt(RcBlock<dyn Fn(*mut NSString)>),
    /// A question for the user rather than the page's script (see [`ask`]):
    /// told whether they allowed it.
    Permission(Box<dyn FnOnce(bool)>),
}

impl DialogReply {
    fn answer(&mut self, ok: bool, text: &str) {
        match self.0.take() {
            None => {}
            Some(DialogBlock::Alert(done)) => done.call(()),
            Some(DialogBlock::Confirm(done)) => done.call((Bool::new(ok),)),
            Some(DialogBlock::Prompt(done)) if ok => {
                let text = NSString::from_str(text);
                // WebKit copies the string during the call.
                done.call((Retained::as_ptr(&text).cast_mut(),));
            }
            Some(DialogBlock::Prompt(done)) => done.call((std::ptr::null_mut(),)),
            Some(DialogBlock::Permission(done)) => done(ok),
        }
    }
}

impl Drop for DialogReply {
    fn drop(&mut self) {
        self.answer(false, "");
    }
}

struct DelegateIvars {
    handle: u32,
}

define_class!(
    /// The page's navigation and UI delegate, and the observer of its title,
    /// address and progress. It only queues events.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "HalWebDelegate"]
    #[ivars = DelegateIvars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl WKNavigationDelegate for Delegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_policy(
            &self,
            _web_view: &WKWebView,
            action: &WKNavigationAction,
            decision: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            decision.call((self.decide(action),));
        }

        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        fn decide_response_policy(
            &self,
            _web_view: &WKWebView,
            response: &WKNavigationResponse,
            decision: &block2::DynBlock<dyn Fn(WKNavigationResponsePolicy)>,
        ) {
            decision.call((downloads::response_policy(response),));
        }

        #[unsafe(method(webView:navigationAction:didBecomeDownload:))]
        fn action_became_download(
            &self,
            _web_view: &WKWebView,
            _action: &WKNavigationAction,
            download: &WKDownload,
        ) {
            downloads::start(self.mtm(), self.ivars().handle, download);
        }

        #[unsafe(method(webView:navigationResponse:didBecomeDownload:))]
        fn response_became_download(
            &self,
            _web_view: &WKWebView,
            _response: &WKNavigationResponse,
            download: &WKDownload,
        ) {
            downloads::start(self.mtm(), self.ivars().handle, download);
        }

        #[unsafe(method(webView:didStartProvisionalNavigation:))]
        fn did_start(&self, _web_view: &WKWebView, _navigation: Option<&WKNavigation>) {
            set_error(self.ivars().handle, None);
            send(Event::Changed(self.ivars().handle));
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn did_fail_provisional(&self, _web_view: &WKWebView, _navigation: Option<&WKNavigation>, error: &NSError) {
            self.failed(error);
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn did_fail(&self, _web_view: &WKWebView, _navigation: Option<&WKNavigation>, error: &NSError) {
            self.failed(error);
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        fn did_commit(&self, _web_view: &WKWebView, _navigation: Option<&WKNavigation>) {
            // The page it was asked from is gone.
            dismiss_dialog(self.ivars().handle);
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, _web_view: &WKWebView, _navigation: Option<&WKNavigation>) {
            send(Event::Changed(self.ivars().handle));
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn content_terminated(&self, web_view: &WKWebView) {
            // The page's process crashed or was killed: load it again.
            // SAFETY: a live web view, on the main thread.
            unsafe { web_view.reload() };
        }
    }

    unsafe impl WKUIDelegate for Delegate {
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create_web_view(
            &self,
            _web_view: &WKWebView,
            _configuration: &WKWebViewConfiguration,
            action: &WKNavigationAction,
            _features: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            // A new window (target="_blank", window.open): a new tab instead.
            if let Some(url) = action_url(action) {
                send(Event::NewWindow(self.ivars().handle, url));
            }
            None
        }

        #[unsafe(method(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:))]
        fn run_open_panel(
            &self,
            _web_view: &WKWebView,
            parameters: &WKOpenPanelParameters,
            _frame: &WKFrameInfo,
            done: &block2::DynBlock<dyn Fn(*mut NSArray<NSURL>)>,
        ) {
            // SAFETY: a getter with no arguments on the live parameters WebKit
            // passed, on the main thread (where WebKit calls its delegates).
            let multiple = unsafe { parameters.allowsMultipleSelection() };
            // SAFETY: as above.
            let directories = unsafe { parameters.allowsDirectories() };
            // Answered once the user has picked; if the event goes nowhere
            // (the app is shutting down), dropping it answers "none".
            send(Event::PickFiles { multiple, directories, reply: FilesReply(Some(done.copy())) });
        }

        #[unsafe(method(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn run_alert(
            &self,
            _web_view: &WKWebView,
            message: &NSString,
            frame: &WKFrameInfo,
            done: &block2::DynBlock<dyn Fn()>,
        ) {
            self.dialog("alert", message, None, frame, DialogBlock::Alert(done.copy()));
        }

        #[unsafe(method(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn run_confirm(
            &self,
            _web_view: &WKWebView,
            message: &NSString,
            frame: &WKFrameInfo,
            done: &block2::DynBlock<dyn Fn(Bool)>,
        ) {
            self.dialog("confirm", message, None, frame, DialogBlock::Confirm(done.copy()));
        }

        #[unsafe(method(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:))]
        fn run_prompt(
            &self,
            _web_view: &WKWebView,
            prompt: &NSString,
            default_text: Option<&NSString>,
            frame: &WKFrameInfo,
            done: &block2::DynBlock<dyn Fn(*mut NSString)>,
        ) {
            self.dialog("prompt", prompt, default_text, frame, DialogBlock::Prompt(done.copy()));
        }

        #[unsafe(method(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:))]
        fn request_media_capture(
            &self,
            _web_view: &WKWebView,
            _origin: &WKSecurityOrigin,
            frame: &WKFrameInfo,
            kind: WKMediaCaptureType,
            decision: &block2::DynBlock<dyn Fn(WKPermissionDecision)>,
        ) {
            let kind = match kind {
                WKMediaCaptureType::Camera => "camera",
                WKMediaCaptureType::Microphone => "microphone",
                WKMediaCaptureType::CameraAndMicrophone => "camera-microphone",
                // Something newer: nobody's been asked about it.
                _ => {
                    decision.call((WKPermissionDecision::Deny,));
                    return;
                }
            };
            let decision = decision.copy();
            ask(
                self.ivars().handle,
                kind,
                "",
                frame_origin(frame),
                Box::new(move |ok| {
                    decision.call((if ok {
                        WKPermissionDecision::Grant
                    } else {
                        WKPermissionDecision::Deny
                    },));
                }),
            );
        }
    }

    impl Delegate {
        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn observe(
            &self,
            _key_path: Option<&NSString>,
            _object: Option<&AnyObject>,
            _change: Option<&NSDictionary>,
            _context: *mut std::ffi::c_void,
        ) {
            send(Event::Changed(self.ivars().handle));
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker, handle: u32) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars { handle });
        // SAFETY: NSObject's designated initializer, on a fresh allocation.
        unsafe { msg_send![super(this), init] }
    }

    /// Links WebKit can't show go to their app; ⌘-clicked links open in a
    /// new tab, as in a browser; links with `download` are saved.
    fn decide(&self, action: &WKNavigationAction) -> WKNavigationActionPolicy {
        let Some(url) = action_url(action) else {
            return WKNavigationActionPolicy::Allow;
        };
        let scheme = url.split_once(':').map(|(s, _)| s.to_ascii_lowercase()).unwrap_or_default();
        if !matches!(scheme.as_str(), "http" | "https" | "about" | "data" | "blob" | "file") {
            send(Event::External(url));
            return WKNavigationActionPolicy::Cancel;
        }
        // SAFETY: getters with no arguments on the live action WebKit passed,
        // on the main thread (where WebKit calls its delegates).
        let kind = unsafe { action.navigationType() };
        // SAFETY: as above.
        let flags = unsafe { action.modifierFlags() };
        // SAFETY: as above.
        let download = unsafe { action.shouldPerformDownload() };
        if download {
            return WKNavigationActionPolicy::Download;
        }
        if kind == WKNavigationType::LinkActivated && flags.contains(NSEventModifierFlags::Command)
        {
            send(Event::NewWindow(self.ivars().handle, url));
            return WKNavigationActionPolicy::Cancel;
        }
        WKNavigationActionPolicy::Allow
    }

    /// A JavaScript dialog: kept on the page until its plugin answers it.
    fn dialog(
        &self,
        kind: &str,
        message: &NSString,
        default_text: Option<&NSString>,
        frame: &WKFrameInfo,
        block: DialogBlock,
    ) {
        let info = WebviewDialogInfo {
            kind: kind.to_owned(),
            message: message.to_string(),
            default_text: default_text.map(|t| t.to_string()).unwrap_or_default(),
            origin: frame_origin(frame),
        };
        put_dialog(self.ivars().handle, Dialog { info, reply: DialogReply(Some(block)) });
    }

    fn failed(&self, error: &NSError) {
        // Cancelled (another load started) and "frame load interrupted"
        // (a download or a policy change) aren't failures to show.
        let code = error.code();
        let domain = error.domain().to_string();
        let quiet = (domain == "NSURLErrorDomain" && code == -999)
            || (domain == "WebKitErrorDomain" && code == 102);
        if !quiet {
            set_error(self.ivars().handle, Some(error.localizedDescription().to_string()));
        }
        send(Event::Changed(self.ivars().handle));
    }
}

struct WebViewIvars {
    handle: u32,
}

define_class!(
    /// A `WKWebView` that says when it takes the keyboard.
    #[unsafe(super(WKWebView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "HalWebView"]
    #[ivars = WebViewIvars]
    struct HalWebView;

    impl HalWebView {
        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            // SAFETY: forwarding to WKWebView's own implementation.
            let took: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if took {
                PENDING_FOCUS.set(Some(self.ivars().handle));
                send(Event::Focused(self.ivars().handle));
            }
            took
        }

        /// The app has no Edit menu, whose items would send these: ⌘C, ⌘V,
        /// ⌘X, ⌘A, ⌘Z and ⇧⌘Z go to the page's own editing actions.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            // (No `return` in these bodies: the macro wraps them.)
            let edited = has_keyboard(self)
                // SAFETY: an action WKWebView implements (`copy:`…), sent with no sender.
                && edit_action(event).is_some_and(|action| unsafe { self.tryToPerform_with(action, None) });
            // SAFETY: forwarding to WKWebView's own implementation.
            edited || unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            // SAFETY: as above.
            let gave: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if gave {
                send(Event::Changed(self.ivars().handle));
            }
            gave
        }

        /// Mouse 4 (button 3) and Mouse 5 (button 4) navigate back and forward.
        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            match event.buttonNumber() {
                3 => send(Event::MouseNavigate { handle: self.ivars().handle, forward: false }),
                4 => send(Event::MouseNavigate { handle: self.ivars().handle, forward: true }),
                // SAFETY: forwarding other buttons (middle click, etc.) to WKWebView.
                _ => unsafe { msg_send![super(self), otherMouseDown: event] },
            }
        }
    }
);

/// The editing action a key equivalent stands for, if it's one.
fn edit_action(event: &NSEvent) -> Option<Sel> {
    let flags = event.modifierFlags() & NSEventModifierFlags::DeviceIndependentFlagsMask;
    let shift = flags.contains(NSEventModifierFlags::Shift);
    if flags - NSEventModifierFlags::Shift != NSEventModifierFlags::Command {
        return None;
    }
    let key = event.charactersIgnoringModifiers()?.to_string().to_lowercase();
    Some(match (key.as_str(), shift) {
        ("c", false) => sel!(copy:),
        ("v", false) => sel!(paste:),
        ("x", false) => sel!(cut:),
        ("a", false) => sel!(selectAll:),
        ("z", false) => sel!(undo:),
        ("z", true) => sel!(redo:),
        _ => return None,
    })
}

/// What a page needs from the frame that draws it.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Placed {
    bounds: Bounds<Pixels>,
    /// The part of `bounds` that isn't clipped away.
    visible: Bounds<Pixels>,
}

struct Page {
    /// Its number in `hal browser` (1, 2, 3…): the lowest no open page had
    /// when it opened, kept until it closes, so a number from
    /// `hal browser list` never comes to mean another page while it's open.
    number: u32,
    plugin: String,
    on_change: String,
    web: Retained<HalWebView>,
    /// Clips the page to what's visible of its node.
    holder: Retained<NSView>,
    delegate: Retained<Delegate>,
    /// Where it is in the window, if it's showing, and the container's
    /// height then (AppKit's y counts from the bottom, so it moves with it).
    shown: Option<(Placed, f64)>,
    /// Drawn in the frame being painted, and where.
    drawn: Option<Placed>,
    /// Where it was drawn in the last frame that showed it. A frame that
    /// reuses its view's drawing from the frame before (the view didn't
    /// change, so GPUI didn't paint it again) leaves it there.
    last: Option<Placed>,
    /// The plugin view that drew it last.
    view: Option<u64>,
    error: Option<String>,
    /// Shown in place of the page while it's covered.
    snapshot: Option<Arc<RenderImage>>,
    snapshotting: bool,
    /// Covered in the last frame (see `end_frame`): its snapshot is drawn
    /// in its place.
    covered: bool,
    /// It had the keyboard when it was covered: it gets it back when it's
    /// uncovered, if GPUI's focus is back on its view by then.
    regain_keyboard: bool,
    /// `webview-focus` was called while the page wasn't mounted or was covered;
    /// hand it the keyboard once it's shown and its view has GPUI focus.
    want_focus: bool,
    /// What it waits on the user for, oldest first: a JavaScript dialog, or
    /// questions (see [`ask`]; a script can start several downloads at once).
    /// Its plugin sees and answers the first.
    dialogs: VecDeque<Dialog>,
    /// It had the keyboard when a dialog came, and gave it to GPUI for the
    /// plugin's bar: it gets it back once its last dialog is answered (the
    /// plugin may answer a question itself, from what the user said before).
    lent_keyboard: bool,
}

impl Page {
    /// Whether its scripts (and so its pictures) wait on a JavaScript
    /// dialog. A question for the user (see [`ask`]) doesn't stop the page.
    fn script_waits(&self) -> bool {
        self.dialogs.iter().any(|d| !matches!(d.reply.0, Some(DialogBlock::Permission(_))))
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        // The dialogs it waits on go unanswered (Cancel) while the web view
        // is still alive: fields drop after this, `web` before `dialogs`.
        for mut dialog in std::mem::take(&mut self.dialogs) {
            dialog.reply.answer(false, "");
        }
        // SAFETY: we added these observers in `open`, with this observer.
        unsafe {
            for key in OBSERVED {
                self.web.removeObserver_forKeyPath(&self.delegate, &NSString::from_str(key));
            }
            self.web.setNavigationDelegate(None);
            self.web.setUIDelegate(None);
            self.web.stopLoading();
        }
        self.holder.removeFromSuperview();
    }
}

/// Where a converted snapshot goes: (page handle, image).
type SnapshotSender = mpsc::UnboundedSender<(u32, Arc<RenderImage>)>;

thread_local! {
    static PAGES: RefCell<BTreeMap<u32, Page>> = const { RefCell::new(BTreeMap::new()) };
    static NEXT: Cell<u32> = const { Cell::new(0) };
    static EVENTS: RefCell<Option<mpsc::UnboundedSender<Event>>> = const { RefCell::new(None) };
    /// Snapshots converted on another thread (`Event` isn't `Send`).
    static SNAPSHOTS: RefCell<Option<SnapshotSender>> = const { RefCell::new(None) };
    /// A page took the keyboard, and GPUI hasn't been told yet: don't hand
    /// the keyboard back to GPUI in the meantime.
    static PENDING_FOCUS: Cell<Option<u32>> = const { Cell::new(None) };
    /// What GPUI drew this frame over part of the window, that pages under
    /// it must not hide (see `obstruct`), tagged by the plugin view that drew
    /// it (`None` for root-level overlays like toasts).
    static OBSTRUCTIONS: RefCell<Vec<(Option<u64>, Bounds<Pixels>)>> = const { RefCell::new(Vec::new()) };
    /// Obstructions from the previous frame, carried forward for cached views
    /// whose paint wasn't re-run this frame (`reused`).
    static LAST_OBSTRUCTIONS: RefCell<Vec<(Option<u64>, Bounds<Pixels>)>> =
        const { RefCell::new(Vec::new()) };
    static DATA_STORE: RefCell<Option<Retained<WKWebsiteDataStore>>> = const { RefCell::new(None) };
    /// GPUI's view, where the keyboard goes back to (as of the last frame).
    static GPUI_VIEW: RefCell<Option<Retained<NSView>>> = const { RefCell::new(None) };
}

fn send(event: Event) {
    EVENTS.with_borrow(|tx| {
        if let Some(tx) = tx {
            let _ = tx.unbounded_send(event);
        }
    });
}

fn set_error(handle: u32, error: Option<String>) {
    // Called from WebKit's callbacks, which may come while a page is being
    // set up (borrowed): then there's nothing to clear yet anyway.
    PAGES.with(|pages| {
        if let Ok(mut pages) = pages.try_borrow_mut()
            && let Some(page) = pages.get_mut(&handle)
        {
            page.error = error;
        }
    });
}

fn action_url(action: &WKNavigationAction) -> Option<String> {
    // SAFETY: plain getters on live objects, on the main thread.
    unsafe { action.request().URL() }.and_then(|url| url.absoluteString()).map(|s| s.to_string())
}

/// Start handling WebKit's events. Call once, at launch.
pub fn init(cx: &mut App) {
    let (tx, mut rx) = mpsc::unbounded();
    EVENTS.set(Some(tx));
    cx.spawn(async move |cx| {
        while let Some(first) = rx.next().await {
            // Progress comes in bursts: tell each plugin once per batch.
            let mut batch = vec![first];
            while let Ok(more) = rx.try_recv() {
                batch.push(more);
            }
            cx.update(|cx| handle_events(batch, cx));
        }
    })
    .detach();
    let (tx, mut rx) = mpsc::unbounded();
    SNAPSHOTS.set(Some(tx));
    cx.spawn(async move |cx| {
        while let Some((handle, image)) = rx.next().await {
            cx.update(|cx| handle_events(vec![Event::Snapshot(handle, image)], cx));
        }
    })
    .detach();
}

fn handle_events(batch: Vec<Event>, cx: &mut App) {
    let mut changed: Vec<u32> = Vec::new();
    for event in batch {
        match event {
            Event::Changed(handle) => changed.push(handle),
            Event::Download(handle) => {
                downloads::tick(cx);
                changed.push(handle);
            }
            Event::Dialog(handle) => {
                // A page waiting on a dialog can't take keys: they go to
                // GPUI, for the plugin's dialog.
                let web = PAGES.with_borrow(|pages| pages.get(&handle).map(|p| p.web.clone()));
                if let Some(web) = web.filter(|web| has_keyboard(web)) {
                    release_keyboard(&web);
                    PAGES.with_borrow_mut(|pages| {
                        if let Some(page) = pages.get_mut(&handle) {
                            page.lent_keyboard = true;
                        }
                    });
                }
                changed.push(handle);
            }
            Event::Focused(handle) => {
                PENDING_FOCUS.set(None);
                let view = PAGES.with_borrow(|pages| pages.get(&handle).and_then(|p| p.view));
                if let Some(view) = view {
                    crate::plugins::inputs::with_window(cx, |window, cx| {
                        crate::plugins::screen::focus_view_itself(view, window, cx)
                    });
                }
                changed.push(handle);
            }
            Event::NewWindow(handle, url) => {
                let plugin =
                    PAGES.with_borrow(|pages| pages.get(&handle).map(|p| p.plugin.clone()));
                if let Some(plugin) = plugin {
                    crate::plugins::registry::open_in_tab(url, &plugin, cx);
                }
            }
            Event::External(url) => cx.open_url(&url),
            Event::PickFiles { multiple, directories, reply } => {
                pick_files(multiple, directories, reply, cx)
            }
            Event::MouseNavigate { handle, forward } => {
                let view = PAGES.with_borrow(|pages| pages.get(&handle).and_then(|p| p.view));
                if let Some(view) = view {
                    crate::plugins::inputs::with_window(cx, |window, cx| {
                        crate::plugins::screen::focus_view_itself(view, window, cx)
                    });
                }
                crate::plugins::root::navigate_history(forward, cx);
            }
            Event::Snapshot(handle, image) => {
                PAGES.with_borrow_mut(|pages| {
                    if let Some(page) = pages.get_mut(&handle) {
                        page.snapshotting = false;
                        page.snapshot = Some(image);
                    }
                });
                cx.refresh_windows();
            }
        }
    }
    changed.sort_unstable();
    changed.dedup();
    let mut targets: Vec<(String, String)> = PAGES.with_borrow(|pages| {
        changed
            .iter()
            .filter_map(|h| match pages.get(h) {
                Some(page) => Some(page),
                // A page that's closed, with downloads that carry on: its
                // plugin hears through another of its pages, if it has one.
                None => {
                    let plugin = downloads::plugin_of(*h)?;
                    pages.values().find(|p| p.plugin == plugin)
                }
            })
            .map(|p| (p.plugin.clone(), p.on_change.clone()))
            .collect()
    });
    targets.sort_unstable();
    targets.dedup();
    for (plugin, action) in targets {
        crate::plugins::registry::dispatch(&plugin, None, t::UiEvent::Action(action), cx);
    }
}

/// Ask which files (or folders: `<input webkitdirectory>`) to give a page.
fn pick_files(multiple: bool, directories: bool, reply: FilesReply, cx: &mut App) {
    let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
        files: !directories,
        directories,
        multiple,
        prompt: Some("Choose".into()),
    });
    cx.spawn(async move |_| {
        let paths = match picked.await {
            Ok(Ok(Some(paths))) => paths,
            Ok(Err(err)) => {
                log!("[webview] couldn't ask for files: {err:#}");
                Vec::new()
            }
            _ => Vec::new(),
        };
        reply.answer(&paths);
    })
    .detach();
}

/// One profile per app data folder, kept by WebKit: test instances
/// (`HAL_DATA_DIR`) don't share the app's cookies.
fn data_store(mtm: MainThreadMarker) -> Retained<WKWebsiteDataStore> {
    DATA_STORE.with_borrow_mut(|store| {
        store
            .get_or_insert_with(|| {
                let uuid = profile_uuid(&crate::store::data_dir().to_string_lossy());
                let uuid = NSUUID::initWithUUIDString(NSUUID::alloc(), &NSString::from_str(&uuid));
                match uuid {
                    // SAFETY: a valid, non-zero identifier, on the main thread.
                    Some(uuid) => unsafe { WKWebsiteDataStore::dataStoreForIdentifier(&uuid, mtm) },
                    // SAFETY: on the main thread.
                    None => unsafe { WKWebsiteDataStore::defaultDataStore(mtm) },
                }
            })
            .clone()
    })
}

/// Clear the active profile's WebKit records after the old process has quit,
/// before any new page can open or write another cookie.
pub(crate) fn clear_profile_data() -> anyhow::Result<()> {
    use objc2_foundation::{NSDate, NSRunLoop};
    let mtm =
        MainThreadMarker::new().ok_or_else(|| anyhow::anyhow!("WebKit needs the main thread"))?;
    let done = std::rc::Rc::new(std::cell::Cell::new(false));
    let flag = done.clone();
    let completion = RcBlock::new(move || flag.set(true));
    // SAFETY: this synchronous class method runs on the main thread.
    let types = unsafe { WKWebsiteDataStore::allWebsiteDataTypes(mtm) };
    // SAFETY: the store and types belong to this profile and the main thread.
    // WebKit copies the block and invokes it on this run loop.
    unsafe {
        data_store(mtm).removeDataOfTypes_modifiedSince_completionHandler(
            &types,
            &NSDate::distantPast(),
            &completion,
        );
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let run_loop = NSRunLoop::mainRunLoop();
    while !done.get() {
        anyhow::ensure!(std::time::Instant::now() < deadline, "Timed out clearing browser data");
        run_loop.runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.05));
    }
    Ok(())
}

/// What Safari adds to WebKit's user agent (`Version/26.1 Safari/605.1.15`).
/// Without it sites see an unknown browser, and some (Google's) serve a basic
/// page. The version is the installed Safari's, so the agent matches it.
fn safari_token() -> String {
    let version = NSBundle::bundleWithPath(&NSString::from_str("/Applications/Safari.app"))
        .and_then(|b| {
            b.objectForInfoDictionaryKey(&NSString::from_str("CFBundleShortVersionString"))
        })
        .and_then(|v| v.downcast::<NSString>().ok())
        .map(|v| v.to_string())
        .unwrap_or_else(|| "26.0".to_owned());
    format!("Version/{version} Safari/605.1.15")
}

/// A stable UUID for a data folder (two 64-bit FNV-1a hashes), shaped as a
/// version 8 ("custom") UUID so it's never all zeros.
fn profile_uuid(data_dir: &str) -> String {
    let fnv = |seed: u64| {
        data_dir.bytes().fold(seed, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
    };
    let (hi, lo) = (fnv(0xcbf2_9ce4_8422_2325), fnv(0x6c62_272e_07bb_0142));
    let hi = (hi & !0xf000) | 0x8000; // version 8
    let lo = (lo & !(0b11 << 62)) | (0b10 << 62); // RFC 4122 variant
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        hi >> 32,
        (hi >> 16) & 0xffff,
        hi & 0xffff,
        lo >> 48,
        lo & 0xffff_ffff_ffff
    )
}

/// A handle no page has had, in this process or the one before a restart in
/// place: plugins keep handles across a restart (in session state) and find
/// out the page is gone from `webview-state`, so a new page must never get
/// an old one's number. Handles start from the time, in steps of 256 a second.
fn next_handle() -> u32 {
    let mut next = NEXT.get();
    if next == 0 {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        // Wraps after about six months, long past any page's life.
        next = u32::try_from(secs & 0x00ff_ffff).unwrap_or_default() << 8;
    }
    next = next.wrapping_add(1).max(1);
    NEXT.set(next);
    next
}

/// Match a page's `prefers-color-scheme` and under-page background to the app's
/// active theme (dark / OLED black → Dark Aqua, light → Aqua).
fn apply_appearance(web: &WKWebView) {
    let bg = super::theme::app_bg();
    let dark = bg.l < 0.5;
    web.setAppearance(super::backdrop::appearance(dark).as_deref());
    // SAFETY: a live web view on the main thread; color is a valid NSColor.
    unsafe { web.setUnderPageBackgroundColor(Some(&super::backdrop::ns_color(bg))) };
}

/// Update every open page's `NSAppearance` when the app's theme changes.
pub fn sync_appearance() {
    if MainThreadMarker::new().is_none() {
        return;
    }
    let webs: Vec<Retained<HalWebView>> =
        PAGES.with_borrow(|pages| pages.values().map(|p| p.web.clone()).collect());
    for web in webs {
        apply_appearance(&web);
    }
}

/// `webview-open`.
pub fn open(plugin: &str, url: &str, on_change: &str) -> Result<u32, String> {
    let mtm = MainThreadMarker::new().ok_or("Pages can only be opened on the main thread.")?;
    let handle = next_handle();
    // SAFETY: WebKit's configuration and view setup, on the main thread, with
    // objects we own; the delegate outlives the view's weak references to it
    // (both live in the page, which unhooks them on drop).
    let (web, holder, delegate) = unsafe {
        let config = WKWebViewConfiguration::new(mtm);
        config.setWebsiteDataStore(&data_store(mtm));
        config.setApplicationNameForUserAgent(Some(&NSString::from_str(&safari_token())));
        let zero = NSRect::new(NSPoint::new(0., 0.), NSSize::new(0., 0.));
        // Not zero: a local PDF or video loads before the page is first put
        // anywhere, and WebKit fits one loaded at no size to that for good
        // instead of refitting it as the page grows.
        let initial = NSRect::new(NSPoint::new(0., 0.), NSSize::new(800., 600.));
        let web = HalWebView::alloc(mtm).set_ivars(WebViewIvars { handle });
        let web: Retained<HalWebView> =
            msg_send![super(web), initWithFrame: initial, configuration: &*config];
        let delegate = Delegate::new(mtm, handle);
        web.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        web.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        web.setAllowsBackForwardNavigationGestures(true);
        web.setInspectable(true);
        for key in OBSERVED {
            let object: &NSObject = &delegate;
            web.addObserver_forKeyPath_options_context(
                object,
                &NSString::from_str(key),
                NSKeyValueObservingOptions::New,
                std::ptr::null_mut(),
            );
        }
        let holder = NSView::initWithFrame(NSView::alloc(mtm), zero);
        holder.setWantsLayer(true);
        if let Some(layer) = holder.layer() {
            layer.setMasksToBounds(true);
        }
        holder.addSubview(&web);
        holder.setHidden(true);
        (web, holder, delegate)
    };
    apply_appearance(&web);
    let page = Page {
        number: 0,
        plugin: plugin.to_owned(),
        on_change: on_change.to_owned(),
        web,
        holder,
        delegate,
        shown: None,
        drawn: None,
        last: None,
        view: None,
        error: None,
        snapshot: None,
        snapshotting: false,
        covered: false,
        regain_keyboard: false,
        want_focus: false,
        dialogs: VecDeque::new(),
        lent_keyboard: false,
    };
    // Listed first, so an address it can't load is reported for it; loaded
    // outside the borrow, since WebKit may call back.
    let web = page.web.clone();
    PAGES.with_borrow_mut(|pages| {
        let mut page = page;
        page.number = lowest_free(pages.values().map(|p| p.number));
        pages.insert(handle, page)
    });
    load(&web, url);
    Ok(handle)
}

fn load(web: &WKWebView, url: &str) {
    let url = url.trim();
    if url.is_empty() {
        return;
    }
    let Some(ns_url) = NSURL::URLWithString(&NSString::from_str(url)) else {
        set_error_now(web, format!("“{url}” isn't an address."));
        return;
    };
    // SAFETY: loading into a live web view, on the main thread.
    unsafe {
        if ns_url.isFileURL() {
            // Let it read the folder the file is in (pages load their
            // stylesheets and scripts from beside them).
            let folder = ns_url.URLByDeletingLastPathComponent().unwrap_or_else(|| ns_url.clone());
            web.loadFileURL_allowingReadAccessToURL(&ns_url, &folder);
        } else {
            web.loadRequest(&NSURLRequest::requestWithURL(&ns_url));
        }
    }
}

/// An error for the page `web` is, when there's no navigation to report it.
fn set_error_now(web: &WKWebView, error: String) {
    let handle =
        PAGES.with_borrow(|pages| pages.iter().find(|(_, p)| **p.web == *web).map(|(h, _)| *h));
    if let Some(handle) = handle {
        set_error(handle, Some(error));
        send(Event::Changed(handle));
    }
}

/// The web view of `plugin`'s page `handle`, not borrowed (WebKit may call
/// back into this module while we use it).
fn web_of(plugin: &str, handle: u32) -> Option<Retained<HalWebView>> {
    PAGES.with_borrow(|pages| {
        pages.get(&handle).filter(|p| p.plugin == plugin).map(|p| p.web.clone())
    })
}

pub fn navigate(plugin: &str, handle: u32, url: &str) {
    if let Some(web) = web_of(plugin, handle) {
        // Leaving the page: its dialog goes (it might hold up the load).
        dismiss_dialog(handle);
        load(&web, url);
    }
}

pub fn back(plugin: &str, handle: u32) {
    if let Some(web) = web_of(plugin, handle) {
        dismiss_dialog(handle);
        // SAFETY: a live web view, on the main thread.
        unsafe { web.goBack() };
    }
}

pub fn forward(plugin: &str, handle: u32) {
    if let Some(web) = web_of(plugin, handle) {
        dismiss_dialog(handle);
        // SAFETY: as above.
        unsafe { web.goForward() };
    }
}

pub fn reload(plugin: &str, handle: u32) {
    if let Some(web) = web_of(plugin, handle) {
        dismiss_dialog(handle);
        set_error(handle, None);
        // SAFETY: as above.
        unsafe { web.reload() };
    }
}

pub fn stop(plugin: &str, handle: u32) {
    if let Some(web) = web_of(plugin, handle) {
        // SAFETY: as above.
        unsafe { web.stopLoading() };
    }
}

pub fn set_zoom(plugin: &str, handle: u32, zoom: f32) {
    // NaN survives `clamp`; WebKit would get it.
    if !zoom.is_finite() {
        return;
    }
    if let Some(web) = web_of(plugin, handle) {
        // SAFETY: as above.
        unsafe { web.setPageZoom(zoom.clamp(0.25, 5.) as f64) };
    }
}

pub fn find(plugin: &str, handle: u32, query: &str, forward: bool) {
    let Some(web) = web_of(plugin, handle) else {
        return;
    };
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if query.is_empty() {
        // Selecting nothing clears the find highlight.
        let js =
            NSString::from_str("window.getSelection && window.getSelection().removeAllRanges()");
        // SAFETY: as above.
        unsafe { web.evaluateJavaScript_completionHandler(&js, None) };
        return;
    }
    // SAFETY: as above; the completion block is 'static.
    unsafe {
        let config = WKFindConfiguration::new(mtm);
        config.setBackwards(!forward);
        config.setWraps(true);
        let done = RcBlock::new(|_: NonNull<WKFindResult>| {});
        web.findString_withConfiguration_completionHandler(
            &NSString::from_str(query),
            Some(&config),
            &done,
        );
    }
}

pub fn close(plugin: &str, handle: u32) {
    let page = PAGES.with_borrow_mut(|pages| {
        if pages.get(&handle).is_some_and(|p| p.plugin == plugin) {
            pages.remove(&handle)
        } else {
            None
        }
    });
    release_keyboard_from(page.as_ref());
    // Dropped outside the borrow: WebKit may call back while it stops.
    drop(page);
}

/// Close every page `plugin` opened (it was disabled or removed).
pub fn close_plugin(plugin: &str) {
    let pages: Vec<Page> = PAGES.with_borrow_mut(|pages| {
        pages.extract_if(.., |_, p| p.plugin == plugin).map(|(_, p)| p).collect()
    });
    for page in &pages {
        release_keyboard_from(Some(page));
    }
    drop(pages);
}

/// A page that's going away gives the keyboard back to GPUI's view.
fn release_keyboard_from(page: Option<&Page>) {
    if let Some(page) = page {
        release_keyboard(&page.web);
    }
}

/// If `web` has the keyboard, it goes back to GPUI's view.
fn release_keyboard(web: &HalWebView) {
    if has_keyboard(web)
        && let Some(window) = web.window()
        && let Some(gpui_view) = GPUI_VIEW.with_borrow(Clone::clone)
    {
        window.makeFirstResponder(Some(&gpui_view));
    }
}

/// Who a frame belongs to, as a dialog names it: its host, and port if it
/// has one ("localhost:3000"); empty for a page with none (a file).
pub(super) fn frame_origin(frame: &WKFrameInfo) -> String {
    // SAFETY: a getter with no arguments on a live frame, on the main thread
    // (where WebKit calls its delegates).
    let origin = unsafe { frame.securityOrigin() };
    // SAFETY: as above, on the origin it returned (retained).
    let host = unsafe { origin.host() }.to_string();
    // SAFETY: as above.
    match unsafe { origin.port() } {
        port if port > 0 && !host.is_empty() => format!("{host}:{port}"),
        _ => host,
    }
}

/// Keep `dialog` on page `handle`, after any it already waits on, until its
/// plugin answers it. With no page to keep it, it's answered as Cancel as
/// it drops, outside the borrow.
fn put_dialog(handle: u32, dialog: Dialog) {
    let left_over = PAGES.with(|pages| match pages.try_borrow_mut() {
        Ok(mut pages) => match pages.get_mut(&handle) {
            Some(page) => {
                page.dialogs.push_back(dialog);
                None
            }
            None => Some(dialog),
        },
        Err(_) => Some(dialog),
    });
    drop(left_over);
    send(Event::Dialog(handle));
}

/// Ask the user, through page `handle`'s plugin, whether `origin` may do
/// something: a dialog of `kind` ("download", "camera", "microphone",
/// "camera-microphone"). `answered` hears whether they allowed it; a
/// question that goes unanswered (the page navigated or closed, or another
/// dialog took its place) is a no. The plugin decides whether to show it
/// or answer from what the user told it before.
pub(super) fn ask(
    handle: u32,
    kind: &str,
    message: &str,
    origin: String,
    answered: Box<dyn FnOnce(bool)>,
) {
    let info = WebviewDialogInfo {
        kind: kind.to_owned(),
        message: message.to_owned(),
        default_text: String::new(),
        origin,
    };
    put_dialog(
        handle,
        Dialog { info, reply: DialogReply(Some(DialogBlock::Permission(answered))) },
    );
}

/// `webview-dialog`.
pub fn dialog(plugin: &str, handle: u32) -> Option<WebviewDialogInfo> {
    PAGES.with_borrow(|pages| {
        pages
            .get(&handle)
            .filter(|p| p.plugin == plugin)
            .and_then(|p| p.dialogs.front())
            .map(|d| d.info.clone())
    })
}

/// `webview-answer-dialog`.
pub fn answer_dialog(plugin: &str, handle: u32, ok: bool, text: &str) {
    let (dialog, give_back) = PAGES.with_borrow_mut(|pages| {
        let Some(page) = pages.get_mut(&handle).filter(|p| p.plugin == plugin) else {
            return (None, None);
        };
        let dialog = page.dialogs.pop_front();
        let done = page.dialogs.is_empty() && std::mem::take(&mut page.lent_keyboard);
        (dialog, done.then(|| page.web.clone()))
    });
    // Answered outside the borrow: WebKit may call back meanwhile.
    if let Some(mut dialog) = dialog {
        dialog.reply.answer(ok, text);
        send(Event::Changed(handle));
    }
    if let Some(web) = give_back
        && let Some(window) = web.window()
    {
        window.makeFirstResponder(Some(&web));
    }
}

/// Page `handle` navigated away from its dialogs, or is about to: they go
/// unanswered (Cancel).
fn dismiss_dialog(handle: u32) {
    // Called from WebKit's callbacks too, which may come while the pages
    // are borrowed (a page being set up has no dialog).
    let dialogs = PAGES.with(|pages| {
        pages
            .try_borrow_mut()
            .ok()
            .and_then(|mut pages| {
                let page = pages.get_mut(&handle)?;
                // Gone with them: the page it was lent from is leaving.
                page.lent_keyboard = false;
                Some(std::mem::take(&mut page.dialogs))
            })
            .unwrap_or_default()
    });
    if !dialogs.is_empty() {
        drop(dialogs);
        send(Event::Changed(handle));
    }
}

fn has_keyboard(web: &HalWebView) -> bool {
    web.window().and_then(|w| w.firstResponder()).is_some_and(|r| {
        let r: &AnyObject = &r;
        let web: &AnyObject = web;
        std::ptr::eq(r, web)
    })
}

/// `webview-state`.
pub fn state(plugin: &str, handle: u32) -> Option<WebviewInfo> {
    let web = web_of(plugin, handle)?;
    let error = PAGES.with_borrow(|pages| pages.get(&handle).and_then(|p| p.error.clone()));
    // SAFETY: plain getters on a live web view, on the main thread.
    unsafe {
        Some(WebviewInfo {
            url: web
                .URL()
                .and_then(|u| u.absoluteString())
                .map(|s| s.to_string())
                .unwrap_or_default(),
            title: web.title().map(|s| s.to_string()).unwrap_or_default(),
            loading: web.isLoading(),
            progress: web.estimatedProgress() as f32,
            can_go_back: web.canGoBack(),
            can_go_forward: web.canGoForward(),
            error,
            focused: has_keyboard(&web),
            zoom: web.pageZoom() as f32,
        })
    }
}

/// `webview-focus`: give page `handle` the keyboard (immediately if shown, else
/// as soon as `end_frame` shows it while its view holds GPUI focus).
pub fn focus(plugin: &str, handle: u32) {
    let shown_web = PAGES.with_borrow_mut(|pages| {
        let page = pages.get_mut(&handle).filter(|p| p.plugin == plugin)?;
        if page.shown.is_some() {
            page.want_focus = false;
            Some(page.web.clone())
        } else {
            page.want_focus = true;
            None
        }
    });
    if let Some(web) = shown_web
        && let Some(window) = web.window()
    {
        window.makeFirstResponder(Some(&web));
    }
}

/// Put page `handle` over `bounds` this frame (from the node's canvas, while
/// painting), clipped to the frame's content mask. `view`: the plugin view
/// drawing it. Returns the snapshot to paint instead, while it's covered.
pub fn place(
    handle: u32,
    view: u64,
    bounds: Bounds<Pixels>,
    window: &Window,
) -> Option<Arc<RenderImage>> {
    let visible = bounds.intersect(&window.content_mask().bounds);
    PAGES.with_borrow_mut(|pages| {
        let page = pages.get_mut(&handle)?;
        page.drawn = Some(Placed { bounds, visible });
        page.view = Some(view);
        if page.covered { page.snapshot.clone() } else { None }
    })
}

/// GPUI drew something over `bounds` this frame (toasts, plugin menus/popups)
/// that pages would hide: a page under it is covered (its snapshot drawn
/// instead) until a frame draws nothing over it. `view` is the plugin view that
/// drew the overlay (`None` for root-level layers), so cached views that aren't
/// repainted keep their obstructions across frames. Call while painting, before
/// `end_frame`.
pub fn obstruct(view: Option<u64>, bounds: Bounds<Pixels>) {
    if bounds.size.width > gpui::px(0.) && bounds.size.height > gpui::px(0.) {
        OBSTRUCTIONS.with_borrow_mut(|o| o.push((view, bounds)));
    }
}

/// Which pages something GPUI draws over the app covers this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cover {
    None,
    All,
    /// All but the ones the view with this id drew: the modal's own pages,
    /// which are over the modal rather than under it.
    AllBut(u64),
}

/// After everything else is painted: show the pages drawn this frame where
/// they were drawn, hide the rest, or hide the ones `cover` covers. A page
/// under something `obstruct` named is hidden too. A page of a view in
/// `reused` (drawn this frame as it was in the frame before, without
/// painting) stays where it was. Also hands the keyboard back to GPUI when
/// its focus moved off a page's view, and back to a page that had it before
/// it was covered once it's uncovered.
pub fn end_frame(window: &Window, cover: Cover, reused: &[u64], cx: &App) {
    let mut obstructions = OBSTRUCTIONS.take();
    let fresh = obstructions.len();
    LAST_OBSTRUCTIONS.with_borrow_mut(|last| {
        for &(view, bounds) in last.iter() {
            if let Some(id) = view
                && reused.contains(&id)
                && !obstructions[..fresh].iter().any(|(v, _)| *v == Some(id))
            {
                obstructions.push((Some(id), bounds));
            }
        }
        *last = obstructions.clone();
    });
    let Some((container, gpui_view)) = super::backdrop::container(window) else {
        return;
    };
    GPUI_VIEW.set(Some(gpui_view.clone()));
    let mut to_snapshot = Vec::new();
    let mut give_back = false;
    let mut regain = None;
    let pending = PENDING_FOCUS.get();
    let height = container.bounds().size.height;
    PAGES.with_borrow_mut(|pages| {
        for (&handle, page) in pages.iter_mut() {
            let reused_view = page.view.is_some_and(|view| reused.contains(&view));
            let drawn = page.drawn.take().or(page.last.filter(|_| reused_view));
            page.last = drawn;
            let covered = match cover {
                Cover::None => false,
                Cover::All => true,
                Cover::AllBut(view) => page.view != Some(view),
            } || drawn
                .is_some_and(|p| obstructions.iter().any(|(_, o)| o.intersects(&p.visible)));
            let was_covered = std::mem::replace(&mut page.covered, covered);
            let show = drawn
                .filter(|p| {
                    !covered
                        && p.visible.size.width > gpui::px(0.)
                        && p.visible.size.height > gpui::px(0.)
                })
                .map(|p| (p, height));
            if covered && !was_covered && page.shown.is_some() && !page.snapshotting {
                page.snapshotting = true;
                to_snapshot.push((handle, page.web.clone()));
            }
            if !covered {
                page.snapshot = None;
            }
            let view_focused = || {
                page.view
                    .is_some_and(|v| crate::plugins::screen::view_focused_itself(v, window, cx))
            };
            if has_keyboard(&page.web) && pending != Some(handle) {
                // Covered, it loses the keyboard, and gets it back after.
                page.regain_keyboard = covered;
                page.want_focus = false;
                // The keyboard stays with a shown page only while GPUI's
                // focus is on the view that drew it.
                if show.is_none() || !view_focused() {
                    give_back = true;
                }
            } else if !covered && (page.regain_keyboard || page.want_focus) {
                // Uncovered or newly mounted: GPUI gives its view the keyboard
                // back a frame or two after a modal closes (see
                // `Root::return_keyboard`), and then so do we; not if its focus
                // moved on to another view (⌘K opened something), or the page
                // isn't shown.
                if show.is_some() && view_focused() {
                    page.regain_keyboard = false;
                    page.want_focus = false;
                    regain = Some(page.web.clone());
                } else if (show.is_none() && !page.want_focus)
                    || (!was_covered && focus_moved_off(page.view, cx))
                {
                    page.regain_keyboard = false;
                    page.want_focus = false;
                }
            }
            if show == page.shown {
                continue;
            }
            match show {
                Some((placed, _)) => {
                    // SAFETY: reading the holder's superview, on the main thread.
                    let into_container =
                        unsafe { page.holder.superview() }.is_none_or(|s| *s != *container);
                    if into_container {
                        page.holder.removeFromSuperview();
                        container.addSubview_positioned_relativeTo(
                            &page.holder,
                            NSWindowOrderingMode::Above,
                            Some(&gpui_view),
                        );
                    }
                    let (holder, web) = frames(&container, placed);
                    page.holder.setFrame(holder);
                    page.web.setFrame(web);
                    page.holder.setHidden(false);
                }
                None => page.holder.setHidden(true),
            }
            page.shown = show;
        }
    });
    if give_back && let Some(ns_window) = gpui_view.window() {
        ns_window.makeFirstResponder(Some(&gpui_view));
    }
    // After the loop, so its holder is showing again.
    if let Some(web) = regain
        && let Some(ns_window) = web.window()
    {
        ns_window.makeFirstResponder(Some(&web));
    }
    for (handle, web) in to_snapshot {
        snapshot(handle, &web);
    }
}

/// Whether GPUI's focus is on a view on screen other than `view`.
fn focus_moved_off(view: Option<u64>, cx: &App) -> bool {
    cx.try_global::<crate::plugins::screen::Screen>().is_some_and(|s| {
        s.focused.is_some_and(|f| Some(f) != view && s.views.iter().any(|v| v.id == f))
    })
}

/// A press somewhere GPUI draws: the keyboard goes back to GPUI's view, if a
/// page had it, and a page that was covered won't get it back. (Presses on
/// a page never reach GPUI.)
pub fn window_pressed(window: &Window) {
    let Some((_, gpui_view)) = super::backdrop::container(window) else {
        return;
    };
    PAGES.with_borrow_mut(|pages| {
        // (A press in a modal over it, Settings, doesn't count.)
        for page in pages.values_mut().filter(|p| !p.covered) {
            page.regain_keyboard = false;
            page.want_focus = false;
        }
    });
    let page_has_it = PAGES.with_borrow(|pages| pages.values().any(|p| has_keyboard(&p.web)));
    if page_has_it && let Some(ns_window) = gpui_view.window() {
        PENDING_FOCUS.set(None);
        ns_window.makeFirstResponder(Some(&gpui_view));
    }
}

/// Whether a page has the keyboard (GPUI's own ⌘C etc. should let it be).
pub fn page_has_keyboard() -> bool {
    PAGES.with_borrow(|pages| pages.values().any(|p| has_keyboard(&p.web)))
}

/// The holder's frame in the container, and the page's within the holder.
fn frames(container: &NSView, placed: Placed) -> (NSRect, NSRect) {
    let height = container.bounds().size.height;
    let flipped = container.isFlipped();
    let v = placed.visible;
    let (x, y, w, h) = (
        v.origin.x.as_f32() as f64,
        v.origin.y.as_f32() as f64,
        v.size.width.as_f32() as f64,
        v.size.height.as_f32() as f64,
    );
    let holder_y = if flipped { y } else { height - (y + h) };
    let holder = NSRect::new(NSPoint::new(x, holder_y), NSSize::new(w, h));
    // The page in the holder: shifted by what's clipped off its left and top.
    let b = placed.bounds;
    let (bw, bh) = (b.size.width.as_f32() as f64, b.size.height.as_f32() as f64);
    let dx = b.origin.x.as_f32() as f64 - x;
    let dy_top = b.origin.y.as_f32() as f64 - y;
    // The holder isn't flipped: y counts up from its bottom.
    let web_y = h - (dy_top + bh);
    let web = NSRect::new(NSPoint::new(dx, web_y), NSSize::new(bw, bh));
    (holder, web)
}

/// Take a picture of a page to show while it's covered.
fn snapshot(handle: u32, web: &HalWebView) {
    let clear = move || {
        PAGES.with(|pages| {
            if let Ok(mut pages) = pages.try_borrow_mut()
                && let Some(page) = pages.get_mut(&handle)
            {
                page.snapshotting = false;
            }
        });
    };
    let done = RcBlock::new(move |image: *mut NSImage, _error: *mut NSError| {
        // SAFETY: WebKit passes a live image or null.
        let Some(image) = (unsafe { image.as_ref() }) else {
            clear();
            return;
        };
        // Copy the bitmap here (AppKit's objects stay on the main thread);
        // turn it into pixels on another.
        let Some(captured) = capture(image) else {
            clear();
            return;
        };
        let Some(snapshots) = SNAPSHOTS.with_borrow(Clone::clone) else {
            clear();
            return;
        };
        let spawned =
            std::thread::Builder::new().name("webview-snapshot".into()).spawn(move || {
                if let Some(image) = captured.into_image() {
                    let _ = snapshots.unbounded_send((handle, image));
                }
            });
        if let Err(err) = spawned {
            clear();
            eprintln!("[webview] couldn't convert a snapshot: {err}");
        }
    });
    // SAFETY: a live web view, on the main thread; the block is 'static.
    unsafe { web.takeSnapshotWithConfiguration_completionHandler(None, &done) };
}

/// A snapshot's bitmap, taken out of AppKit on the main thread.
enum Captured {
    /// WebKit's own image, in a layout [`PixelLayout`] reads. CoreGraphics
    /// images are immutable and thread-safe: its pixels are copied out
    /// wherever this goes, not on the main thread.
    Cg { image: Retained<CGImage>, layout: PixelLayout },
    /// 8-bit RGB(A) copied out of a bitmap, rows `row` bytes apart.
    Plain { bytes: Vec<u8>, width: u32, height: u32, layout: PixelLayout, row: usize },
    /// Anything else, through PNG.
    Png(Vec<u8>),
}

impl Captured {
    fn into_rgba(self) -> Option<image::RgbaImage> {
        match self {
            Captured::Cg { image, layout } => {
                let (width, height) = (CGImage::width(Some(&image)), CGImage::height(Some(&image)));
                let row = CGImage::bytes_per_row(Some(&image));
                let provider = CGImage::data_provider(Some(&image))?;
                let data = CGDataProvider::data(Some(&provider))?;
                // SAFETY: `data` is the provider's data copied into a new,
                // immutable `CFData` only we hold, so it can't change while
                // it's borrowed here.
                let bytes = unsafe { data.as_bytes_unchecked() };
                layout.unpack(bytes, u32::try_from(width).ok()?, u32::try_from(height).ok()?, row)
            }
            Captured::Plain { bytes, width, height, layout, row } => {
                layout.unpack(&bytes, width, height, row)
            }
            Captured::Png(png) => {
                image::load_from_memory_with_format(&png, image::ImageFormat::Png)
                    .ok()
                    .map(|i| i.into_rgba8())
            }
        }
    }

    /// As GPUI's image (BGRA).
    fn into_image(self) -> Option<Arc<RenderImage>> {
        let mut bgra = self.into_rgba()?;
        for pixel in bgra.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        Some(Arc::new(RenderImage::new(vec![image::Frame::new(bgra)])))
    }
}

/// Where an 8-bit RGB(A) pixel's channels are in memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PixelLayout {
    /// Bytes a pixel: 3 or 4.
    size: usize,
    /// Byte offsets of red, green and blue in a pixel.
    rgb: [usize; 3],
    /// Byte offset of alpha; `None` when opaque (a skipped byte included).
    alpha: Option<usize>,
    /// The colors are premultiplied by alpha.
    premultiplied: bool,
}

impl PixelLayout {
    const RGB: Self = Self { size: 3, rgb: [0, 1, 2], alpha: None, premultiplied: false };

    /// A CGImage's layout, if it's one this reads: 8-bit RGB, packed, in
    /// any of CoreGraphics' 24- and 32-bit orders.
    fn of_cg(image: &CGImage) -> Option<Self> {
        let image = Some(image);
        let rgb = CGImage::color_space(image)
            .is_some_and(|space| CGColorSpace::model(Some(&space)) == CGColorSpaceModel::RGB);
        let packed = !CGImage::is_mask(image)
            && CGImage::pixel_format_info(image) == CGImagePixelFormatInfo::Packed
            && (CGImage::bitmap_info(image) & CGBitmapInfo::ComponentInfoMask).bits()
                == CGImageComponentInfo::Integer.0;
        if !rgb || !packed || CGImage::bits_per_component(image) != 8 {
            return None;
        }
        Self::of_cg_info(
            CGImage::bits_per_pixel(image),
            CGImage::alpha_info(image),
            CGImage::byte_order_info(image),
        )
    }

    /// [`PixelLayout::of_cg`] for 8-bit components: `bits` a pixel, alpha
    /// as `alpha` says, in byte order `order`.
    fn of_cg_info(
        bits: usize,
        alpha: CGImageAlphaInfo,
        order: CGImageByteOrderInfo,
    ) -> Option<Self> {
        if bits == 24 {
            let default = order == CGImageByteOrderInfo::OrderDefault;
            return (alpha == CGImageAlphaInfo::None && default).then_some(Self::RGB);
        }
        if bits != 32 {
            return None;
        }
        // In the order the alpha info names them (CoreGraphics' "big-endian"
        // order): alpha, or the byte skipped in its place, first or last.
        let (rgb, a) = match alpha {
            CGImageAlphaInfo::PremultipliedLast
            | CGImageAlphaInfo::Last
            | CGImageAlphaInfo::NoneSkipLast => ([0, 1, 2], 3),
            CGImageAlphaInfo::PremultipliedFirst
            | CGImageAlphaInfo::First
            | CGImageAlphaInfo::NoneSkipFirst => ([1, 2, 3], 0),
            _ => return None,
        };
        // A little-endian 32-bit word holds them the other way round.
        let at: fn(usize) -> usize = match order {
            CGImageByteOrderInfo::OrderDefault | CGImageByteOrderInfo::Order32Big => |i| i,
            CGImageByteOrderInfo::Order32Little => |i| 3 - i,
            _ => return None,
        };
        let has_alpha =
            !matches!(alpha, CGImageAlphaInfo::NoneSkipLast | CGImageAlphaInfo::NoneSkipFirst);
        Some(Self {
            size: 4,
            rgb: rgb.map(at),
            alpha: has_alpha.then(|| at(a)),
            premultiplied: matches!(
                alpha,
                CGImageAlphaInfo::PremultipliedLast | CGImageAlphaInfo::PremultipliedFirst
            ),
        })
    }

    /// `width` × `height` pixels laid out so, rows `row` bytes apart, as
    /// straight (not premultiplied) RGBA. `None` if `bytes` is too short.
    fn unpack(self, bytes: &[u8], width: u32, height: u32, row: usize) -> Option<image::RgbaImage> {
        let (w, h) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
        let line_len = w.checked_mul(self.size)?;
        let mut out = Vec::with_capacity(w.checked_mul(h)?.checked_mul(4)?);
        for y in 0..h {
            let start = y.checked_mul(row)?;
            let line = bytes.get(start..start.checked_add(line_len)?)?;
            for px in line.chunks_exact(self.size) {
                let [r, g, b] = self.rgb.map(|i| px[i]);
                let a = self.alpha.map_or(255, |i| px[i]);
                if self.premultiplied && a < 255 {
                    out.extend_from_slice(&[
                        unpremultiply(r, a),
                        unpremultiply(g, a),
                        unpremultiply(b, a),
                        a,
                    ]);
                } else {
                    out.extend_from_slice(&[r, g, b, a]);
                }
            }
        }
        image::RgbaImage::from_raw(width, height, out)
    }
}

/// A color component premultiplied by `alpha`, back to straight, rounded.
fn unpremultiply(c: u8, alpha: u8) -> u8 {
    if alpha == 0 {
        return 0;
    }
    let (c, alpha) = (u16::from(c), u16::from(alpha));
    u8::try_from(((c * 255 + alpha / 2) / alpha).min(255)).unwrap_or(u8::MAX)
}

/// An `NSImage`'s pixels.
fn rgba(image: &NSImage) -> Option<image::RgbaImage> {
    capture(image)?.into_rgba()
}

/// An `NSImage`'s bitmap: its CGImage when it has one this reads, as
/// WebKit's snapshots do (nothing is copied yet); else copied out of a
/// bitmap when that's 8-bit RGB(A), as PNG otherwise.
fn capture(image: &NSImage) -> Option<Captured> {
    if let Some(cg) = cg_image(image)
        && let Some(layout) = PixelLayout::of_cg(&cg)
    {
        return Some(Captured::Cg { image: cg, layout });
    }
    let tiff = image.TIFFRepresentation()?;
    let rep = NSBitmapImageRep::imageRepWithData(&tiff)?;
    let (w, h) = (usize::try_from(rep.pixelsWide()).ok()?, usize::try_from(rep.pixelsHigh()).ok()?);
    let (samples, row) =
        (usize::try_from(rep.samplesPerPixel()).ok()?, usize::try_from(rep.bytesPerRow()).ok()?);
    let format = rep.bitmapFormat();
    let plain = rep.bitsPerSample() == 8
        && !rep.isPlanar()
        && matches!(samples, 3 | 4)
        && !format.contains(NSBitmapFormat::AlphaFirst)
        && !format.contains(NSBitmapFormat::FloatingPointSamples)
        && w > 0
        && h > 0
        && row >= w * samples;
    let data = rep.bitmapData();
    if !plain || data.is_null() {
        return png_bytes(image).map(Captured::Png);
    }
    let layout = match samples {
        3 => PixelLayout::RGB,
        _ => PixelLayout {
            size: 4,
            rgb: [0, 1, 2],
            alpha: Some(3),
            premultiplied: !format.contains(NSBitmapFormat::AlphaNonpremultiplied),
        },
    };
    // SAFETY: a meshed 8-bit bitmap is `bytesPerRow * pixelsHigh` bytes at
    // `bitmapData`, owned by `rep`, which outlives this slice (copied here).
    let bytes = unsafe { std::slice::from_raw_parts(data, row * h) }.to_vec();
    Some(Captured::Plain {
        bytes,
        width: u32::try_from(w).ok()?,
        height: u32::try_from(h).ok()?,
        layout,
        row,
    })
}

/// The CGImage behind an `NSImage`, at its full pixel size: the one WebKit
/// made a snapshot from, handed back as is.
fn cg_image(image: &NSImage) -> Option<Retained<CGImage>> {
    // Its biggest bitmap's size in pixels: a null rect would ask for its
    // size in points, which can be fewer pixels than the bitmap has.
    let reps = image.representations();
    let (w, h) = reps
        .iter()
        .map(|rep| (rep.pixelsWide(), rep.pixelsHigh()))
        .filter(|&(w, h)| w > 0 && h > 0)
        .max()?;
    let mut rect = NSRect::new(NSPoint::new(0., 0.), NSSize::new(w as f64, h as f64));
    // SAFETY: `rect` is a valid rect for the call; no context or hints.
    let cg = unsafe { image.CGImageForProposedRect_context_hints(&mut rect, None, None) }?;
    // Anything but the bitmap itself (AppKit drew a scaled copy): the
    // bitmap's own pixels, through the other path.
    let size = (CGImage::width(Some(&cg)), CGImage::height(Some(&cg)));
    (size == (usize::try_from(w).ok()?, usize::try_from(h).ok()?)).then_some(cg)
}

/// An `NSImage` as PNG.
fn png_bytes(image: &NSImage) -> Option<Vec<u8>> {
    let tiff = image.TIFFRepresentation()?;
    let rep = NSBitmapImageRep::imageRepWithData(&tiff)?;
    // SAFETY: an empty properties dictionary is valid for PNG.
    let png = unsafe {
        rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }?;
    Some(png.to_vec())
}

// ---- For `hal browser` -----------------------------------------------------------------

/// The lowest number from 1 up that `taken` doesn't have.
fn lowest_free(taken: impl Iterator<Item = u32>) -> u32 {
    let taken: std::collections::BTreeSet<u32> = taken.collect();
    (1..).find(|n| !taken.contains(n)).unwrap_or(1)
}

/// A page, as `hal browser` lists it.
pub struct Listed {
    /// Its `hal browser` number (see `Page::number`).
    pub number: u32,
    pub plugin: String,
    pub url: String,
    pub title: String,
    pub shown: bool,
    pub focused: bool,
}

/// The open pages, by number.
pub fn list() -> Vec<Listed> {
    let mut pages: Vec<(u32, String, Retained<HalWebView>, bool)> = PAGES.with_borrow(|pages| {
        pages
            .values()
            .map(|p| (p.number, p.plugin.clone(), p.web.clone(), p.shown.is_some()))
            .collect()
    });
    pages.sort_unstable_by_key(|p| p.0);
    pages
        .into_iter()
        .map(|(number, plugin, web, shown)| {
            // SAFETY: plain getters on a live web view, on the main thread.
            let (url, title) = unsafe {
                (
                    web.URL()
                        .and_then(|u| u.absoluteString())
                        .map(|s| s.to_string())
                        .unwrap_or_default(),
                    web.title().map(|s| s.to_string()).unwrap_or_default(),
                )
            };
            Listed { number, plugin, url, title, shown, focused: has_keyboard(&web) }
        })
        .collect()
}

/// The number of the page `hal browser` means without `--page`: the one with
/// the keyboard, else one on screen, else the newest.
pub fn default_page() -> Option<u32> {
    // By handle, which is the order they opened in.
    let pages: Vec<(u32, Retained<HalWebView>, bool)> = PAGES.with_borrow(|pages| {
        pages.values().map(|p| (p.number, p.web.clone(), p.shown.is_some())).collect()
    });
    pages
        .iter()
        .find(|(_, web, _)| has_keyboard(web))
        .or_else(|| pages.iter().rev().find(|(_, _, shown)| *shown))
        .or(pages.last())
        .map(|(number, _, _)| *number)
}

/// Page `number` (any plugin's), for `hal browser`. Not while it waits on a
/// JavaScript dialog: its scripts and pictures wait too, so nothing would
/// come back until someone answered it. (A permission question doesn't
/// stop the page.)
fn web_for_hal(number: u32) -> Result<Retained<HalWebView>, String> {
    PAGES.with_borrow(|pages| match pages.values().find(|p| p.number == number) {
        None => Err(format!("There's no page {number}. `hal browser` lists them.")),
        Some(page) if page.script_waits() => Err(format!(
            "Page {number} is waiting on a JavaScript dialog (alert, confirm or prompt): \
                 answer it in its pane first."
        )),
        Some(page) => Ok(page.web.clone()),
    })
}

/// Run `js` in page `number` (any plugin's) and get its result as text:
/// strings as they are, other values as JSON.
pub fn eval(number: u32, js: &str) -> oneshot::Receiver<Result<String, String>> {
    let (tx, rx) = oneshot::channel();
    let web = match web_for_hal(number) {
        Ok(web) => web,
        Err(err) => {
            let _ = tx.send(Err(err));
            return rx;
        }
    };
    let tx = RefCell::new(Some(tx));
    let done = RcBlock::new(move |result: *mut AnyObject, error: *mut NSError| {
        let Some(tx) = tx.borrow_mut().take() else {
            return;
        };
        // SAFETY: WebKit passes live objects or null.
        let (result, error) = unsafe { (result.as_ref(), error.as_ref()) };
        let _ = tx.send(match (error, result) {
            (Some(error), _) => Err(js_error(error)),
            (None, None) => Ok(String::new()),
            (None, Some(value)) => Ok(js_value(value)),
        });
    });
    // SAFETY: a live web view, on the main thread; the block is 'static.
    unsafe { web.evaluateJavaScript_completionHandler(&NSString::from_str(js), Some(&done)) };
    rx
}

fn js_error(error: &NSError) -> String {
    // WebKit puts the exception's message in the user info.
    let info = error.userInfo();
    let message = info
        .objectForKey(&NSString::from_str("WKJavaScriptExceptionMessage"))
        .and_then(|m| m.downcast::<NSString>().ok())
        .map(|m| m.to_string());
    message.unwrap_or_else(|| error.localizedDescription().to_string())
}

fn js_value(value: &AnyObject) -> String {
    if let Some(s) = value.downcast_ref::<NSString>() {
        return s.to_string();
    }
    // In an array, so numbers and booleans are valid JSON too (`true`, not `1`).
    let wrapped = NSArray::from_retained_slice(&[value.retain()]);
    // SAFETY: checked with `isValidJSONObject` first.
    let json = unsafe {
        NSJSONSerialization::isValidJSONObject(&wrapped)
            .then(|| {
                NSJSONSerialization::dataWithJSONObject_options_error(
                    &wrapped,
                    NSJSONWritingOptions::empty(),
                )
                .ok()
            })
            .flatten()
    };
    let unwrap = |s: String| {
        s.strip_prefix('[').and_then(|s| s.strip_suffix(']')).map(str::to_owned).unwrap_or(s)
    };
    match json {
        Some(data) => unwrap(String::from_utf8_lossy(&data.to_vec()).into_owned()),
        None => {
            // SAFETY: every object answers `description` with an NSString.
            let description: Retained<NSString> = unsafe { msg_send![value, description] };
            description.to_string()
        }
    }
}

/// Save a picture of page `number` (what's visible of it) as a PNG.
pub fn screenshot(number: u32, path: std::path::PathBuf) -> oneshot::Receiver<Result<(), String>> {
    let (tx, rx) = oneshot::channel();
    let web = match web_for_hal(number) {
        Ok(web) => web,
        Err(err) => {
            let _ = tx.send(Err(err));
            return rx;
        }
    };
    let tx = RefCell::new(Some(tx));
    let done = RcBlock::new(move |image: *mut NSImage, error: *mut NSError| {
        let Some(tx) = tx.borrow_mut().take() else {
            return;
        };
        // SAFETY: WebKit passes live objects or null.
        let (image, error) = unsafe { (image.as_ref(), error.as_ref()) };
        let result = match (image, error) {
            (Some(image), _) => png_bytes(image)
                .ok_or_else(|| "Couldn't encode the picture.".to_owned())
                .and_then(|png| {
                    std::fs::write(&path, png).map_err(|e| format!("{}: {e}", path.display()))
                }),
            (None, Some(error)) => Err(error.localizedDescription().to_string()),
            (None, None) => Err("WebKit took no picture (is the page shown?).".to_owned()),
        };
        let _ = tx.send(result);
    });
    // SAFETY: a live web view, on the main thread; the block is 'static.
    let _ = MainThreadMarker::new().map(|mtm| unsafe {
        let config = WKSnapshotConfiguration::new(mtm);
        web.takeSnapshotWithConfiguration_completionHandler(Some(&config), &done);
    });
    rx
}

/// Pictures of the pages on screen, for a window capture (GPUI's render of
/// the window can't see them): where each is (its bounds, and the part of it
/// that's visible, in window points) and its picture, when WebKit has it.
/// A page waiting on a JavaScript dialog is left out: WebKit can't take its
/// picture until the dialog's answered.
#[allow(clippy::type_complexity, reason = "one use, spelled out in the doc")]
pub fn capture_pages()
-> Vec<(Bounds<Pixels>, Bounds<Pixels>, oneshot::Receiver<Option<image::RgbaImage>>)> {
    let shown: Vec<(Placed, Retained<HalWebView>)> = PAGES.with_borrow(|pages| {
        pages
            .values()
            .filter(|p| !p.script_waits())
            .filter_map(|p| Some((p.shown?.0, p.web.clone())))
            .collect()
    });
    shown
        .into_iter()
        .map(|(placed, web)| {
            let (tx, rx) = oneshot::channel();
            let tx = RefCell::new(Some(tx));
            let done = RcBlock::new(move |image: *mut NSImage, _error: *mut NSError| {
                let Some(tx) = tx.borrow_mut().take() else {
                    return;
                };
                // SAFETY: WebKit passes a live image or null.
                let picture = unsafe { image.as_ref() }.and_then(rgba);
                let _ = tx.send(picture);
            });
            // SAFETY: a live web view, on the main thread; the block is 'static.
            unsafe { web.takeSnapshotWithConfiguration_completionHandler(None, &done) };
            (placed.bounds, placed.visible, rx)
        })
        .collect()
}

/// Paint `page` (a picture of a page at `bounds`) into `window_image`, a
/// capture of a window `window_width` points wide, keeping to `visible`.
pub fn paste_page(
    window_image: &mut image::RgbaImage,
    window_width: f32,
    bounds: Bounds<Pixels>,
    visible: Bounds<Pixels>,
    page: &image::RgbaImage,
) {
    if window_width <= 0. || bounds.size.width <= gpui::px(0.) || bounds.size.height <= gpui::px(0.)
    {
        return;
    }
    let scale = window_image.width() as f32 / window_width;
    let to_px = |v: Pixels| (v.as_f32() * scale).round().max(0.) as u32;
    let (w, h) = (to_px(bounds.size.width).max(1), to_px(bounds.size.height).max(1));
    let page = image::imageops::resize(page, w, h, image::imageops::FilterType::Triangle);
    let (x0, y0) = (to_px(bounds.origin.x), to_px(bounds.origin.y));
    let (vx0, vy0) = (to_px(visible.origin.x), to_px(visible.origin.y));
    let (vx1, vy1) = (vx0 + to_px(visible.size.width), vy0 + to_px(visible.size.height));
    for y in vy0..vy1.min(window_image.height()) {
        for x in vx0..vx1.min(window_image.width()) {
            if let Some(pixel) = page.get_pixel_checked(x.wrapping_sub(x0), y.wrapping_sub(y0)) {
                window_image.put_pixel(x, y, *pixel);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_captured_snapshot_becomes_bgra() {
        // Two RGB pixels a row, rows padded to 8 bytes.
        let bytes = vec![1, 2, 3, 4, 5, 6, 0, 0, 7, 8, 9, 10, 11, 12, 0, 0];
        let captured =
            Captured::Plain { bytes, width: 2, height: 2, layout: PixelLayout::RGB, row: 8 };
        let image = captured.into_image().expect("an image");
        assert_eq!(
            image.as_bytes(0),
            Some(&[3, 2, 1, 255, 6, 5, 4, 255, 9, 8, 7, 255, 12, 11, 10, 255][..])
        );
        let rgba = vec![1, 2, 3, 4];
        let layout = PixelLayout { size: 4, rgb: [0, 1, 2], alpha: Some(3), premultiplied: false };
        let captured = Captured::Plain { bytes: rgba, width: 1, height: 1, layout, row: 4 };
        assert_eq!(captured.into_image().expect("an image").as_bytes(0), Some(&[3, 2, 1, 4][..]));
    }

    #[test]
    fn cg_layouts_find_each_channel() {
        use CGImageAlphaInfo as A;
        use CGImageByteOrderInfo as O;
        let layout = |alpha, order| PixelLayout::of_cg_info(32, alpha, order);
        // BGRA in memory, as WebKit's snapshots are.
        let bgra = layout(A::PremultipliedFirst, O::Order32Little).expect("a layout");
        assert_eq!((bgra.rgb, bgra.alpha, bgra.premultiplied), ([2, 1, 0], Some(3), true));
        let rgba = layout(A::Last, O::OrderDefault).expect("a layout");
        assert_eq!((rgba.rgb, rgba.alpha, rgba.premultiplied), ([0, 1, 2], Some(3), false));
        let argb = layout(A::First, O::Order32Big).expect("a layout");
        assert_eq!((argb.rgb, argb.alpha), ([1, 2, 3], Some(0)));
        let xbgr = layout(A::NoneSkipLast, O::Order32Little).expect("a layout");
        assert_eq!((xbgr.rgb, xbgr.alpha), ([3, 2, 1], None));
        assert_eq!(PixelLayout::of_cg_info(24, A::None, O::OrderDefault), Some(PixelLayout::RGB));
        // What it doesn't read: no alpha in 32 bits, 16-bit orders, alpha only.
        assert_eq!(layout(A::None, O::OrderDefault), None);
        assert_eq!(layout(A::Last, O::Order16Little), None);
        assert_eq!(PixelLayout::of_cg_info(8, A::Only, O::OrderDefault), None);
    }

    #[test]
    fn unpacking_straightens_premultiplied_pixels_and_skips_padding() {
        let bgra = PixelLayout::of_cg_info(
            32,
            CGImageAlphaInfo::PremultipliedFirst,
            CGImageByteOrderInfo::Order32Little,
        )
        .expect("a layout");
        // One opaque pixel, one half-transparent red, then 4 bytes of padding.
        let bytes = [30, 20, 10, 255, 0, 0, 128, 128, 9, 9, 9, 9];
        let image = bgra.unpack(&bytes, 2, 1, 12).expect("an image");
        assert_eq!(image.as_raw(), &[10, 20, 30, 255, 255, 0, 0, 128]);
        // A transparent pixel stays black, not a division by zero.
        assert_eq!(unpremultiply(0, 0), 0);
        assert_eq!(unpremultiply(64, 128), 128);
        // Too few bytes for the rows it says it has.
        assert!(bgra.unpack(&bytes, 2, 2, 12).is_none());
    }

    #[test]
    fn profile_uuids_are_stable_and_well_formed() {
        let a = profile_uuid("/Users/x/Library/Application Support/Halicarnassus");
        assert_eq!(a, profile_uuid("/Users/x/Library/Application Support/Halicarnassus"));
        assert_ne!(a, profile_uuid("/tmp/hal-test"));
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "8", "version 8");
        assert!(matches!(&a[19..20], "8" | "9" | "a" | "b"), "RFC 4122 variant");
    }

    #[test]
    fn page_numbers_fill_the_lowest_gap() {
        assert_eq!(lowest_free([].into_iter()), 1);
        assert_eq!(lowest_free([1, 2, 3].into_iter()), 4);
        // Page 2 closed: the next page takes 2; 3 keeps its number.
        assert_eq!(lowest_free([3, 1].into_iter()), 2);
    }
}
