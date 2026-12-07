//! Where what runs now came from, for the few decisions a paired device's
//! view must never reach (`docs/design/desktop-remote-terminals.md`,
//! "Remote views never end B's shells"): ending a shell or any process
//! through the task manager, disabling or resetting a plugin with processes
//! running, declining a process grant, mutating the layout through a
//! forwarded command or call, and routing a `Close` to this computer's
//! layout.
//!
//! It's [`Provenance`], kept in a thread-local, and it isn't where work is
//! delivered ([`super::registry::remote_origin`]): a timer a remote view's
//! render armed fires as this computer's own, but it stays
//! [`Provenance::Remote`].
//!
//! - **Local is set affirmatively** ([`local`]) by the host's own pipeline
//!   (`call_as_host`), `hal` and agent calls, and the built-in terminal's
//!   verified reaper rounds; and, where nothing is set yet
//!   ([`local_unless_set`]), by window input, keybindings, menus and the
//!   palette, local renders and host-originated events.
//! - **Remote** is set while a remote view's event or render is handled,
//!   and wins over everything it's joined with.
//! - **Every queue captures it** ([`capture`]) when it takes work, and
//!   restores it ([`Captured::run`], [`Captured::within`]) when that work
//!   runs. Coalesced work joins what each part brought ([`Captured::join`]).
//! - **Unknown** is what a queue captured with nothing set: a site that
//!   should have been marked wasn't. It counts as Remote, and a decision it
//!   refuses logs a warning naming the plugin and the site ([`refused`]), so
//!   the gap shows rather than a plugin quietly losing a function.

use std::{
    cell::Cell,
    panic::Location,
    pin::Pin,
    task::{Context as TaskContext, Poll},
};

/// Where what runs now came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provenance {
    /// This computer's own: its window's input, its `hal` and agent calls,
    /// the host's own pipeline, host events.
    Local,
    /// A paired device's view: its event or render, or what either set off.
    Remote,
    /// A queue captured nothing: counts as [`Provenance::Remote`].
    Unknown,
}

impl Provenance {
    /// Both at once (coalesced work): Remote wins, then Unknown.
    #[must_use]
    pub fn join(self, other: Self) -> Self {
        use Provenance::{Local, Remote, Unknown};
        match (self, other) {
            (Remote, _) | (_, Remote) => Remote,
            (Unknown, _) | (_, Unknown) => Unknown,
            (Local, Local) => Local,
        }
    }

    /// Whether it may not end a shell or reach the layout.
    #[must_use]
    pub fn restricted(self) -> bool {
        self != Self::Local
    }
}

/// The provenance and, for an Unknown one, the queue it came through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Context {
    provenance: Provenance,
    site: Option<&'static Location<'static>>,
}

impl Context {
    fn join(self, other: Self) -> Self {
        let provenance = self.provenance.join(other.provenance);
        // The site that made it what it is.
        let site = if self.provenance == provenance { self.site } else { other.site };
        Self { provenance, site: site.or(self.site).or(other.site) }
    }
}

thread_local! {
    /// What runs now; `None` while nothing set it (between callbacks).
    static CURRENT: Cell<Option<Context>> = const { Cell::new(None) };
}

/// Where what runs now came from; Unknown while nothing set it.
pub fn current() -> Provenance {
    CURRENT.get().map_or(Provenance::Unknown, |c| c.provenance)
}

/// Whether what runs now is restricted ([`Provenance::restricted`]).
pub fn restricted() -> bool {
    current().restricted()
}

/// Whether anything set it: a queue that ran this restored it, or an entry
/// marked it.
#[cfg(test)]
pub fn is_set() -> bool {
    CURRENT.get().is_some()
}

/// Restores what was set before, even if what ran in between unwinds.
#[must_use = "the provenance is reset as soon as the guard drops"]
pub struct Scope {
    outer: Option<Context>,
}

impl Drop for Scope {
    fn drop(&mut self) {
        CURRENT.set(self.outer);
    }
}

fn set(context: Context) -> Scope {
    Scope { outer: CURRENT.replace(Some(context)) }
}

/// This computer's own from here, whatever came before: only for the
/// host's own pipeline and what it has checked (see the module docs).
pub fn enter_local() -> Scope {
    set(Context { provenance: Provenance::Local, site: None })
}

/// A remote view's from here: it wins over anything already set.
pub fn enter_remote() -> Scope {
    let remote = Context { provenance: Provenance::Remote, site: None };
    set(CURRENT.get().map_or(remote, |outer| outer.join(remote)))
}

/// An entry this computer's window, palette or host events reach:
/// Local if nothing set it, else what a queue restored stays.
pub fn enter_local_unless_set() -> Scope {
    let context = CURRENT.get().unwrap_or(Context { provenance: Provenance::Local, site: None });
    set(context)
}

/// Run `f` as this computer's own ([`enter_local`]).
pub fn local<R>(f: impl FnOnce() -> R) -> R {
    let _scope = enter_local();
    f()
}

/// Run `f` as a remote view's ([`enter_remote`]).
#[cfg(test)]
pub fn remote<R>(f: impl FnOnce() -> R) -> R {
    let _scope = enter_remote();
    f()
}

/// What a queue took with its work, to set again when the work runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Captured(Context);

/// What runs now, for the queue calling this to keep with its work.
/// Nothing set is Unknown, named by where it was captured.
#[track_caller]
pub fn capture() -> Captured {
    Captured(
        CURRENT
            .get()
            .unwrap_or(Context { provenance: Provenance::Unknown, site: Some(Location::caller()) }),
    )
}

/// [`capture`] for a host event's queue: what's set, else Local, as
/// nothing remote enqueues the host's own events ([`local_unless_set`]).
pub fn capture_host_event() -> Captured {
    Captured(CURRENT.get().unwrap_or(Context { provenance: Provenance::Local, site: None }))
}

impl Captured {
    /// This computer's own: for work the host queues itself.
    pub const LOCAL: Self = Self(Context { provenance: Provenance::Local, site: None });

    /// Another device's: for what a remote request sets off.
    pub const REMOTE: Self = Self(Context { provenance: Provenance::Remote, site: None });

    /// Nothing known, here: counts as remote, and warns, naming where this
    /// was called, when it refuses something.
    #[track_caller]
    pub fn unknown() -> Self {
        Self(Context { provenance: Provenance::Unknown, site: Some(Location::caller()) })
    }

    #[cfg(test)]
    pub fn provenance(self) -> Provenance {
        self.0.provenance
    }

    /// Both together, for coalesced work.
    #[must_use]
    pub fn join(self, other: Self) -> Self {
        Self(self.0.join(other.0))
    }

    /// Set it again until the scope drops, joined with whatever's set
    /// already (a remote outer stays remote).
    pub fn enter(self) -> Scope {
        set(CURRENT.get().map_or(self.0, |outer| outer.join(self.0)))
    }

    /// Run `f` with it set again ([`Captured::enter`]).
    pub fn run<R>(self, f: impl FnOnce() -> R) -> R {
        let _scope = self.enter();
        f()
    }

    /// `future`, with it set again each time it's polled: every
    /// `cx.update` the future runs sees it.
    pub fn within<F: Future>(self, future: F) -> Within<F> {
        Within { captured: self, future: Box::pin(future) }
    }
}

/// [`Captured::within`]'s future.
pub struct Within<F> {
    captured: Captured,
    future: Pin<Box<F>>,
}

impl<F: Future> Future for Within<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<F::Output> {
        let _scope = self.captured.enter();
        self.future.as_mut().poll(cx)
    }
}

/// `cx.defer`, with what runs now captured and restored when `f` runs.
#[track_caller]
pub fn defer(cx: &mut gpui::App, f: impl FnOnce(&mut gpui::App) + 'static) {
    let captured = capture();
    cx.defer(move |cx| captured.run(|| f(cx)));
}

/// [`defer`] from this computer's own window input or a host event: Local
/// unless a queue set it already ([`capture_host_event`]).
pub fn defer_local(cx: &mut gpui::App, f: impl FnOnce(&mut gpui::App) + 'static) {
    let captured = capture_host_event();
    cx.defer(move |cx| captured.run(|| f(cx)));
}

/// Whether `what`, which `plugin` set off, is refused now for coming from a
/// remote view, or from somewhere unknown, which counts as one. An Unknown
/// refusal logs a warning naming the plugin and the queue it came through,
/// so a capture site that was missed shows.
pub fn refused(plugin: &str, what: &str) -> bool {
    let context = CURRENT.get();
    match context.map(|c| c.provenance) {
        Some(Provenance::Local) => false,
        Some(Provenance::Remote) => true,
        Some(Provenance::Unknown) | None => {
            let site = context
                .and_then(|c| c.site)
                .map_or_else(|| "nowhere marked".to_owned(), ToString::to_string);
            log!(
                "[plugins] warning: {plugin}: {what} refused, where it came from is unknown \
                 (queued at {site}): counted as a remote view's"
            );
            #[cfg(test)]
            tests::WARNED.with_borrow_mut(|w| w.push((plugin.to_owned(), site)));
            true
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::RefCell;

    use super::*;

    thread_local! {
        /// The (plugin, site) of every Unknown refusal ([`refused`]).
        pub static WARNED: RefCell<Vec<(String, String)>> =
            const { RefCell::new(Vec::new()) };
    }

    /// The Unknown refusals since the last take: (plugin, site).
    pub fn warned() -> Vec<(String, String)> {
        WARNED.with_borrow_mut(std::mem::take)
    }

    #[test]
    fn nothing_set_is_unknown_and_restricted() {
        assert!(!is_set());
        assert_eq!(current(), Provenance::Unknown);
        assert!(restricted());
    }

    #[test]
    fn remote_wins_over_everything_it_joins() {
        use Provenance::{Local, Remote, Unknown};
        for p in [Local, Remote, Unknown] {
            assert_eq!(Remote.join(p), Remote);
            assert_eq!(p.join(Remote), Remote);
        }
        assert_eq!(Local.join(Unknown), Unknown);
        assert_eq!(Local.join(Local), Local);
    }

    #[test]
    fn scopes_restore_what_was_set() {
        local(|| {
            assert_eq!(current(), Provenance::Local);
            remote(|| {
                assert_eq!(current(), Provenance::Remote);
                // Local from an unset entry doesn't clear it.
                let unless = enter_local_unless_set();
                assert_eq!(current(), Provenance::Remote);
                drop(unless);
                // The host's own does.
                local(|| assert_eq!(current(), Provenance::Local));
                assert_eq!(current(), Provenance::Remote);
            });
            assert_eq!(current(), Provenance::Local);
        });
        assert!(!is_set());
        let unless = enter_local_unless_set();
        assert_eq!(current(), Provenance::Local);
        drop(unless);
        assert!(!is_set());
    }

    #[test]
    fn a_scope_resets_even_when_what_ran_unwinds() {
        let unwound = std::panic::catch_unwind(|| remote(|| panic!("in a remote view's work")));
        assert!(unwound.is_err());
        assert!(!is_set(), "no mark left behind");
        let captured = remote(capture);
        let unwound = std::panic::catch_unwind(|| captured.run(|| panic!("in its timer")));
        assert!(unwound.is_err());
        assert!(!is_set(), "no mark left behind");
    }

    #[test]
    fn a_capture_restores_and_joins() {
        let tainted = remote(capture);
        let local_work = local(capture);
        let unknown = capture();
        assert_eq!(tainted.provenance(), Provenance::Remote);
        assert_eq!(local_work.provenance(), Provenance::Local);
        assert_eq!(unknown.provenance(), Provenance::Unknown);
        tainted.run(|| assert_eq!(current(), Provenance::Remote));
        assert!(!is_set());
        // A remote outer keeps it remote.
        remote(|| local_work.run(|| assert_eq!(current(), Provenance::Remote)));
        assert_eq!(local_work.join(tainted).provenance(), Provenance::Remote);
        assert_eq!(local_work.join(unknown).provenance(), Provenance::Unknown);
    }

    #[test]
    fn an_unknown_refusal_warns_with_its_site_and_a_remote_one_doesnt() {
        warned();
        let (site, captured) = (Location::caller(), capture());
        assert!(captured.run(|| refused("x.plugin", "ending a shell")));
        let seen = warned();
        assert_eq!(seen.len(), 1);
        let (plugin, at) = &seen[0];
        assert_eq!(plugin, "x.plugin");
        // Where it was captured: here.
        assert!(at.starts_with(&format!("{}:{}:", site.file(), site.line())), "{at}");
        assert!(remote(|| refused("x.plugin", "ending a shell")));
        assert!(!local(|| refused("x.plugin", "ending a shell")));
        assert!(warned().is_empty());
    }

    /// `defer` keeps what was set where it was called; `defer_local` is
    /// Local where nothing was (window input, host events), and keeps what
    /// a queue set.
    #[test]
    fn deferred_work_runs_with_what_was_set_when_it_was_queued() {
        let app = gpui::TestAppContext::single();
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let record = |seen: &std::rc::Rc<std::cell::RefCell<Vec<Provenance>>>| {
            let seen = seen.clone();
            move |_: &mut gpui::App| seen.borrow_mut().push(current())
        };
        app.update(|cx| {
            remote(|| defer(cx, record(&seen)));
            local(|| defer(cx, record(&seen)));
            defer(cx, record(&seen));
            defer_local(cx, record(&seen));
            remote(|| defer_local(cx, record(&seen)));
        });
        app.run_until_parked();
        use Provenance::{Local, Remote, Unknown};
        assert_eq!(*seen.borrow(), [Remote, Local, Unknown, Local, Remote]);
        assert!(!is_set());
    }

    #[test]
    fn a_future_sees_it_on_every_poll() {
        let captured = remote(capture);
        let mut seen = Vec::new();
        let future = captured.within(async {
            seen.push(current());
            futures::future::ready(()).await;
            seen.push(current());
        });
        futures::executor::block_on(future);
        assert_eq!(seen, [Provenance::Remote, Provenance::Remote]);
        assert!(!is_set());
    }
}

#[cfg(test)]
#[path = "provenance_queues_tests.rs"]
mod queues_tests;
