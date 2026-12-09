//! Web pages in the window (`webview-*`): the system's WebKit, no bundled engine.
//!
//! Each page is a `WKWebView` that GPUI shows as a [`NativeView`]: the node a
//! plugin put it on (`webview-show`) draws it as an element, GPUI composites
//! it with the rest of the window, and whatever GPUI paints after it (a menu, a
//! modal, an approval card, a toast) draws over the live page. A page no
//! frame draws (a background tab) is hidden. Its web content runs in WebKit's
//! own processes, so an idle page costs the app little, and macOS keeps the
//! engine up to date.
//!
//! **The keyboard** follows GPUI's focus: a page has it while its
//! `NativeView`'s focus handle is focused, which a click on the page does.
//! That handle is one of its view's focusable widgets (as a terminal's is), so
//! the app moves view focus to the pane that drew it, and gives the keyboard
//! back to it after a modal closes. The app's commands and keys
//! (`RunPluginCommand`…) are reserved: GPUI sees them before the page. Other
//! keys go to the page first, and come back to GPUI if it leaves them. A click
//! anywhere GPUI draws hands the keyboard back to the page's view.
//!
//! WebKit calls back on the main thread, outside any GPUI context: callbacks
//! only queue an [`Event`], which a task in the app handles (`init`).

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque, btree_map},
    ptr::NonNull,
};

use block2::RcBlock;
use futures::{StreamExt as _, channel::mpsc, channel::oneshot};
use gpui::{
    AnyElement, App, Bounds, FocusHandle, Focusable as _, IntoElement as _, NativeView, Pixels,
    Window,
};
use objc2::{
    AnyThread as _, DefinedClass as _, MainThreadMarker, MainThreadOnly, Message as _,
    define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject, Sel},
    sel,
};
use objc2_app_kit::{
    NSAppearanceCustomization as _, NSBitmapFormat, NSBitmapImageFileType, NSBitmapImageRep,
    NSEvent, NSEventModifierFlags, NSImage, NSResponder, NSView,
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
    /// Page `handle`'s last dialog was answered: it gets back the keyboard
    /// it lent its plugin's bar.
    Refocus(u32),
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

struct Page {
    /// Its number in `hal browser` (1, 2, 3…): the lowest no open page had
    /// when it opened, kept until it closes, so a number from
    /// `hal browser list` never comes to mean another page while it's open.
    number: u32,
    plugin: String,
    on_change: String,
    web: Retained<HalWebView>,
    delegate: Retained<Delegate>,
    /// The page in the window, once a view has drawn it there (see
    /// [`element`]). GPUI hides it while no frame draws it, and takes it out
    /// of the window when this is dropped.
    native: Option<NativeView>,
    /// The plugin view that drew it last. A page is shown in one place at a
    /// time (`webview-show`); drawn by two views in a frame, it shows where it
    /// was painted first, which may not be this one.
    view: Option<u64>,
    error: Option<String>,
    /// `webview-focus` was called before any view drew the page: it takes the
    /// keyboard when one first does, if that view has it then.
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
    }
}

thread_local! {
    static PAGES: RefCell<BTreeMap<u32, Page>> = const { RefCell::new(BTreeMap::new()) };
    static NEXT: Cell<u32> = const { Cell::new(0) };
    static EVENTS: RefCell<Option<mpsc::UnboundedSender<Event>>> = const { RefCell::new(None) };
    static DATA_STORE: RefCell<Option<Retained<WKWebsiteDataStore>>> = const { RefCell::new(None) };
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
                // A page waiting on a dialog can't take keys: they go to its
                // view, for the plugin's dialog bar.
                crate::plugins::inputs::with_window(cx, |window, cx| {
                    if release_keyboard(handle, window, cx) {
                        PAGES.with_borrow_mut(|pages| {
                            if let Some(page) = pages.get_mut(&handle) {
                                page.lent_keyboard = true;
                            }
                        });
                    }
                });
                changed.push(handle);
            }
            Event::Focused(handle) => {
                // GPUI focused the page's handle as it took the keyboard (a
                // click): view focus moves to the view that drew it.
                let page = PAGES.with_borrow(|pages| {
                    let page = pages.get(&handle)?;
                    Some((page.native.as_ref()?.focus_handle(cx), page.view))
                });
                if let Some((focus, view)) = page {
                    crate::plugins::screen::focus_widget(&focus, view, cx);
                }
                changed.push(handle);
            }
            Event::Refocus(handle) => {
                // Not if the user has gone elsewhere since it lent it.
                let view = PAGES.with_borrow(|pages| pages.get(&handle).and_then(|p| p.view));
                crate::plugins::inputs::with_window(cx, |window, cx| {
                    if view
                        .is_some_and(|v| crate::plugins::screen::view_focused_itself(v, window, cx))
                    {
                        focus_page(handle, window, cx);
                    }
                });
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
                // The pane clicked in is the one that goes back or forward.
                crate::plugins::inputs::with_window(cx, |window, cx| {
                    focus_page(handle, window, cx)
                });
                crate::plugins::root::navigate_history(forward, cx);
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
        prompt: Some(gpui::SharedString::new_static("Choose")),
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
    let (web, delegate) = unsafe {
        let config = WKWebViewConfiguration::new(mtm);
        config.setWebsiteDataStore(&data_store(mtm));
        config.setApplicationNameForUserAgent(Some(&NSString::from_str(&safari_token())));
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
        (web, delegate)
    };
    apply_appearance(&web);
    let page = Page {
        number: 0,
        plugin: plugin.to_owned(),
        on_change: on_change.to_owned(),
        web,
        delegate,
        native: None,
        view: None,
        error: None,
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

/// Show `error` on page `handle` (its load failed before WebKit had it:
/// a remote document that didn't come).
pub fn fail(handle: u32, error: String) {
    set_error(handle, Some(error));
    send(Event::Changed(handle));
}

/// Whether `plugin`'s page `handle` is still open.
pub fn is_open(plugin: &str, handle: u32) -> bool {
    PAGES.with_borrow(|pages| pages.get(&handle).is_some_and(|p| p.plugin == plugin))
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
    let page = PAGES.with_borrow_mut(|pages| match pages.entry(handle) {
        btree_map::Entry::Occupied(e) if e.get().plugin == plugin => Some(e.remove()),
        _ => None,
    });
    // Dropped outside the borrow: WebKit may call back while it stops, and
    // GPUI hands the keyboard back to its own view as the page leaves.
    if page.is_some() {
        crate::computers::documents::closed(handle);
    }
    drop(page);
}

/// Close every page `plugin` opened (it was disabled or removed).
pub fn close_plugin(plugin: &str) {
    let pages: Vec<(u32, Page)> =
        PAGES.with_borrow_mut(|pages| pages.extract_if(.., |_, p| p.plugin == plugin).collect());
    for (handle, _) in &pages {
        crate::computers::documents::closed(*handle);
    }
    drop(pages);
}

/// If page `handle` has the keyboard, it goes to the view that drew the
/// page. Whether it had it.
fn release_keyboard(handle: u32, window: &mut Window, cx: &mut App) -> bool {
    let page = PAGES.with_borrow(|pages| {
        let page = pages.get(&handle)?;
        Some((page.native.as_ref()?.focus_handle(cx), page.view?))
    });
    let Some(view) = page.and_then(|(focus, view)| focus.is_focused(window).then_some(view)) else {
        return false;
    };
    crate::plugins::screen::focus_view_itself(view, window, cx);
    true
}

/// Give page `handle` the keyboard, and view focus to the view that drew it.
/// A page no view has drawn yet takes it when one does.
fn focus_page(handle: u32, window: &mut Window, cx: &mut App) {
    let page = PAGES.with_borrow_mut(|pages| {
        let page = pages.get_mut(&handle)?;
        match &page.native {
            Some(native) => Some((native.focus_handle(cx), page.view)),
            None => {
                page.want_focus = true;
                None
            }
        }
    });
    if let Some((focus, view)) = page {
        window.focus(&focus, cx);
        crate::plugins::screen::focus_widget(&focus, view, cx);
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
            return (None, false);
        };
        let dialog = page.dialogs.pop_front();
        let done = page.dialogs.is_empty() && std::mem::take(&mut page.lent_keyboard);
        (dialog, done)
    });
    // Answered outside the borrow: WebKit may call back meanwhile.
    if let Some(mut dialog) = dialog {
        dialog.reply.answer(ok, text);
        send(Event::Changed(handle));
    }
    if give_back {
        // With the window, once the plugin's call is over.
        send(Event::Refocus(handle));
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

/// `webview-focus`: give page `handle` the keyboard (once a view draws it,
/// if none has yet).
pub fn focus(plugin: &str, handle: u32, cx: &mut App) {
    if web_of(plugin, handle).is_none() {
        return;
    }
    crate::plugins::inputs::with_window(cx, |window, cx| focus_page(handle, window, cx));
}

/// Page `handle` as an element, filling the node of view `view` it's shown
/// over, and the handle that gives it the keyboard (one of the view's
/// focusable widgets). `None` if there's no such page, or the window can't
/// show it.
pub fn element(
    handle: u32,
    view: u64,
    window: &mut Window,
    cx: &mut App,
) -> Option<(AnyElement, FocusHandle)> {
    let (web, native, want_focus) = PAGES.with_borrow_mut(|pages| {
        let page = pages.get_mut(&handle)?;
        page.view = Some(view);
        Some((page.web.clone(), page.native.clone(), std::mem::take(&mut page.want_focus)))
    })?;
    let native = match native {
        Some(native) => native,
        None => {
            let native = attach(&web, window, cx)?;
            PAGES.with_borrow_mut(|pages| {
                if let Some(page) = pages.get_mut(&handle) {
                    page.native = Some(native.clone());
                }
            });
            if want_focus {
                // After this frame, which registers the handle as its view's.
                window.defer(cx, move |window, cx| {
                    if crate::plugins::screen::view_focused_itself(view, window, cx) {
                        focus_page(handle, window, cx);
                    }
                });
            }
            native
        }
    };
    // Shown where the page hasn't caught up with its node yet (a resize).
    native.set_background(super::theme::app_bg(), cx);
    let focus = native.focus_handle(cx);
    Some((native.into_any_element(), focus))
}

/// Put `web` in `window`, to be drawn as an element.
fn attach(web: &HalWebView, window: &mut Window, cx: &mut App) -> Option<NativeView> {
    let view: &NSView = web;
    let ptr = NonNull::from(view).cast();
    // SAFETY: `web` is a live `NSView` (retained by its page, and by GPUI once
    // attached) in no view hierarchy: pages are only ever attached here, once.
    // GPUI decides its frame, visibility and order from now on; nothing here
    // sets them. (WebKit moves a web view itself only for element fullscreen,
    // which is off by default and never turned on here.)
    let native = match unsafe { NativeView::new(ptr, window, cx) } {
        Ok(native) => native,
        Err(err) => {
            log!("[webview] couldn't show a page: {err:#}");
            return None;
        }
    };
    // The app's own keys and its plugins' commands work whatever the page
    // does with keys. Its editing keys (⌘C, ⌘V…) are the page's.
    {
        use crate::plugins as p;
        native.reserve_action::<p::RunPluginCommand>();
        native.reserve_action::<p::Quit>();
        native.reserve_action::<p::ReloadPlugins>();
        native.reserve_action::<p::RestartInPlace>();
        native.reserve_action::<p::Hide>();
        native.reserve_action::<p::HideOthers>();
        native.reserve_action::<p::Minimize>();
        native.reserve_action::<p::ToggleFullScreen>();
    }
    Some(native)
}

/// A press somewhere GPUI draws (presses on a page, or on what's drawn over
/// it without blocking the mouse, never reach this): the
/// keyboard goes from a page that has it to the view that drew the page, and
/// a page waiting to be focused (`webview-focus`) no longer is.
pub fn window_pressed(window: &mut Window, cx: &mut App) {
    PAGES.with_borrow_mut(|pages| {
        for page in pages.values_mut() {
            page.want_focus = false;
        }
    });
    lend_keyboard(window, cx);
}

/// While something modal is up (an approval card): a page with the keyboard
/// gives it to the view that drew it, so the modal's keys reach GPUI first.
/// The root gives it back once the modal closes, as it does any widget's.
pub fn lend_keyboard(window: &mut Window, cx: &mut App) {
    let handles: Vec<u32> = PAGES.with_borrow(|pages| pages.keys().copied().collect());
    // Only one handle is focused.
    for handle in handles {
        if release_keyboard(handle, window, cx) {
            break;
        }
    }
}

/// Whether a page has the keyboard (GPUI's own ⌘C etc. should let it be).
pub fn page_has_keyboard() -> bool {
    PAGES.with_borrow(|pages| pages.values().any(|p| has_keyboard(&p.web)))
}

/// Where page `web` is on screen, in window points: its bounds, and the part
/// of it that's visible. `None` while it's hidden.
fn on_screen(web: &HalWebView) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
    if web.isHiddenOrHasHiddenAncestor() {
        return None;
    }
    let content = web.window()?.contentView()?;
    let height = content.bounds().size.height;
    let flipped = content.isFlipped();
    let to_window = |rect: NSRect| {
        let rect = web.convertRect_toView(rect, Some(&content));
        let y = if flipped { rect.origin.y } else { height - rect.origin.y - rect.size.height };
        Bounds::new(
            gpui::point(gpui::px(rect.origin.x as f32), gpui::px(y as f32)),
            gpui::size(gpui::px(rect.size.width as f32), gpui::px(rect.size.height as f32)),
        )
    };
    let visible = web.visibleRect();
    if visible.size.width <= 0. || visible.size.height <= 0. {
        return None;
    }
    Some((to_window(web.bounds()), to_window(visible)))
}

/// A picture's bitmap, taken out of AppKit on the main thread.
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
            .map(|p| (p.number, p.plugin.clone(), p.web.clone(), on_screen(&p.web).is_some()))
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
        pages.values().map(|p| (p.number, p.web.clone(), on_screen(&p.web).is_some())).collect()
    });
    pages
        .iter()
        .find(|(_, web, _)| has_keyboard(web))
        .or_else(|| pages.iter().rev().find(|(_, _, shown)| *shown))
        .or_else(|| pages.last())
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
/// the window leaves a hole where each one shows): where each is (its
/// bounds, and the part of it that's visible, in window points) and its
/// picture, when WebKit has it.
/// A page waiting on a JavaScript dialog is left out: WebKit can't take its
/// picture until the dialog's answered.
#[allow(clippy::type_complexity, reason = "one use, spelled out in the doc")]
pub fn capture_pages()
-> Vec<(Bounds<Pixels>, Bounds<Pixels>, oneshot::Receiver<Option<image::RgbaImage>>)> {
    let shown: Vec<(Bounds<Pixels>, Bounds<Pixels>, Retained<HalWebView>)> =
        PAGES.with_borrow(|pages| {
            pages
                .values()
                .filter(|p| !p.script_waits())
                .filter_map(|p| {
                    let (bounds, visible) = on_screen(&p.web)?;
                    Some((bounds, visible, p.web.clone()))
                })
                .collect()
        });
    shown
        .into_iter()
        .map(|(bounds, visible, web)| {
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
            (bounds, visible, rx)
        })
        .collect()
}

/// Paint `page` (a picture of a page at `bounds`) into `window_image`, a
/// capture of a window `window_width` points wide, keeping to `visible`. It
/// goes under what the capture has there: GPUI leaves the page's place
/// transparent, and draws what's over the page (a menu, a modal's dimming)
/// on top, premultiplied.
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
            if let Some(under) = page.get_pixel_checked(x.wrapping_sub(x0), y.wrapping_sub(y0)) {
                let over = window_image.get_pixel_mut(x, y);
                *over = composite_over(*over, *under);
            }
        }
    }
}

/// `over` (premultiplied, from GPUI) drawn over `under` (an opaque page).
fn composite_over(over: image::Rgba<u8>, under: image::Rgba<u8>) -> image::Rgba<u8> {
    let rest = 255 - u16::from(over.0[3]);
    let channel = |i: usize| {
        let under = (u16::from(under.0[i]) * rest + 127) / 255;
        u8::try_from((u16::from(over.0[i]) + under).min(255)).unwrap_or(u8::MAX)
    };
    image::Rgba([channel(0), channel(1), channel(2), 255])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_shows_through_what_the_capture_leaves_clear() {
        let page = image::Rgba([200, 100, 50, 255]);
        // The hole GPUI leaves: the page as it is.
        assert_eq!(composite_over(image::Rgba([0, 0, 0, 0]), page), page);
        // Opaque GPUI content over it (a menu): GPUI's.
        let menu = image::Rgba([10, 20, 30, 255]);
        assert_eq!(composite_over(menu, page), menu);
        // Half-transparent black (a modal's dimming): the page, half as bright.
        assert_eq!(
            composite_over(image::Rgba([0, 0, 0, 128]), page),
            image::Rgba([100, 50, 25, 255])
        );
    }

    #[test]
    fn a_plain_capture_unpacks_rows() {
        // Two RGB pixels a row, rows padded to 8 bytes.
        let bytes = vec![1, 2, 3, 4, 5, 6, 0, 0, 7, 8, 9, 10, 11, 12, 0, 0];
        let captured =
            Captured::Plain { bytes, width: 2, height: 2, layout: PixelLayout::RGB, row: 8 };
        let image = captured.into_rgba().expect("an image");
        assert_eq!(image.as_raw(), &[1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255]);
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
