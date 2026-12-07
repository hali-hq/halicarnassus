//! How the trusted layout says the user closed something (stage 2 of
//! `docs/design/desktop-remote-terminals.md`, "The close signal"), on this
//! device and on a paired computer alike.
//!
//! - **The marker.** `hal.layouts`' close branches (a tab, a pane, a
//!   workspace) publish the references that close removed on the reserved
//!   channel [`CHANNEL`]. The host never lets that publish become an effect
//!   or channel state: [`HostState::take_marker_publish`] keeps it on the
//!   instance, and only an authorized invocation's is read.
//! - **The authorization** ([`Authorization`]) is private and single-use. The
//!   host issues it only at the direct native root-layout entry: the window's
//!   key handler resolving a key to a `hal.layouts` command
//!   ([`run_key_command`]), or a click or key on the layout's own root view
//!   ([`root_view_input`]). Never for `hal` input ([`drive::synthetic`]),
//!   another plugin's request ([`drive::for_plugin`]), a remote view, a user
//!   copy of the layout, timers, replies, popups or forwarded commands: those
//!   all go through [`registry::dispatch`], which issues none.
//! - **What's accepted** ([`accept`]): references from the captured marker
//!   whose terminal was in the before snapshot. A paired computer's go to
//!   `computers::term_close`; this device's own to [`local_closed`].
//! - **The membership query** (`registry::query_layout`) answers whether the
//!   layout still has a terminal anywhere.
//!
//! [`HostState::take_marker_publish`]: super::runtime::HostState::take_marker_publish
//! [`drive::synthetic`]: super::drive::synthetic
//! [`drive::for_plugin`]: super::drive::for_plugin
//! [`registry::dispatch`]: super::registry::dispatch

use std::collections::BTreeSet;

use gpui::App;

use super::{
    channels, drive,
    registry::{self, Origin, PluginRegistry},
    runtime::t,
    screen::Screen,
};
use crate::plugins::config::UiConfig;

/// The reserved channel the layout's close branches publish on.
pub const CHANNEL: &str = "hal.layout-close/v1";
/// Its one key.
pub const KEY: &str = "closed";
/// The trusted layout: the built-in `hal.layouts`, by origin.
pub const LAYOUTS: &str = "hal.layouts";
/// Its layout surface.
pub const TILING: &str = "hal.layouts/tiling";
/// The root layout view's slot (`view::Mount::top`).
const ROOT_SLOT: &str = "layout";

/// The most identities one membership query asks about.
pub const MAX_ASKED: usize = 128;

/// Whether the layout still has a terminal (`has-terminals`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Membership {
    Yes,
    No,
    Unsure,
}

/// `has-terminals`' answer for `count` identities: one word each, `yes`,
/// `no` or `unsure`. Anything else, or another count, is no answer.
pub fn parse_answer(answer: &str, count: usize) -> Option<Vec<Membership>> {
    let words: Vec<Membership> = answer
        .split(' ')
        .filter(|w| !w.is_empty())
        .map(|w| match w {
            "yes" => Some(Membership::Yes),
            "no" => Some(Membership::No),
            "unsure" => Some(Membership::Unsure),
            _ => None,
        })
        .collect::<Option<_>>()?;
    (words.len() == count).then_some(words)
}

/// A call into `plugin` just completed (not a render: `registry::call`):
/// if it's the layout, the state it left is owed a check of what waits on
/// its membership, made once the event is done ([`end_of_event`]) or
/// before the layout is called again ([`before_invoking`]), whichever comes
/// first.
pub fn layout_invoked(plugin: &str, cx: &mut App) {
    if plugin != LAYOUTS {
        return;
    }
    #[cfg(test)]
    tests::INVOCATIONS.with(|n| n.set(n.get() + 1));
    let invoked = cx.default_global::<Invoked>();
    invoked.owed = true;
    if !invoked.queued {
        invoked.queued = true;
        cx.defer(end_of_event);
    }
}

/// A call into `plugin` is about to start, a render included: if it's the
/// layout and the state its last call left is still owed a check, it gets
/// it now, before this call changes it. A terminal the layout put back and
/// then lost again in one batch of effects is still seen back, which
/// cancels what waited on it for good.
pub fn before_invoking(plugin: &str, cx: &mut App) {
    if plugin == LAYOUTS {
        settle_owed(cx);
    }
}

/// The most membership scans between two turns of the run loop
/// ([`settle_owed`]): at about 300 µs each at worst (8,192 references, a
/// release build), at most about 2.4 ms a turn, and only while a close
/// waits.
pub const MAX_SCANS: u8 = 8;

/// A membership query ran (`remote::membership::query`): it counts
/// against [`MAX_SCANS`] until the run loop has had its turn. Not when the
/// effect cycle ends: GPUI runs what the cycle queued, effects queued by
/// those included, before it yields, all of one host event.
pub fn asked(cx: &mut App) {
    #[cfg(test)]
    tests::QUERIES.with(|n| n.set(n.get() + 1));
    let invoked = cx.default_global::<Invoked>();
    invoked.scans = invoked.scans.saturating_add(1);
    if !invoked.resetting {
        invoked.resetting = true;
        cx.spawn(async move |cx| {
            cx.update(|cx| {
                let invoked = cx.default_global::<Invoked>();
                invoked.scans = 0;
                invoked.resetting = false;
            });
        })
        .detach();
    }
}

/// The check the layout's last state is owed, if it is: one query, asking
/// about this device's own closes settling first, then the closes waiting
/// to be sent to paired computers (`remote::closing`,
/// `computers::term_close`); nothing waiting, no query. Each completed
/// invocation's state gets its check, up to [`MAX_SCANS`] a turn of the
/// run loop; past that, every decision still pending is cancelled instead,
/// which only detaches what they were for.
fn settle_owed(cx: &mut App) {
    let invoked = cx.default_global::<Invoked>();
    if !std::mem::take(&mut invoked.owed) {
        return;
    }
    if invoked.scans >= MAX_SCANS {
        // Nothing pending: nothing to give up, and nothing to say.
        if !crate::remote::closing::local_batch(cx).is_empty()
            || crate::computers::term_close::deciding(cx)
        {
            log!(
                "[layout-close] the layout changed too often in one event to check: pending closes only detach"
            );
            crate::remote::closing::local_answers(&[], &[], cx);
            crate::computers::term_close::give_up_deciding(cx);
        }
    } else {
        crate::remote::closing::watch_local(cx);
    }
}

/// The effect cycle that called the layout is done: the state it left is
/// checked.
fn end_of_event(cx: &mut App) {
    settle_owed(cx);
    let invoked = cx.default_global::<Invoked>();
    invoked.queued = false;
    // The check itself called the layout (`terminal-closed`): that's
    // another cycle's.
    if invoked.owed {
        invoked.queued = true;
        cx.defer(end_of_event);
    }
}

/// The checks owed after the layout's calls ([`layout_invoked`]).
#[derive(Default)]
struct Invoked {
    /// The state the layout's last call left hasn't been checked.
    owed: bool,
    /// [`end_of_event`] is on its way.
    queued: bool,
    /// The scans since the run loop last had its turn.
    scans: u8,
    /// Resetting [`Self::scans`] at the run loop's next turn is on its way.
    resetting: bool,
}

impl gpui::Global for Invoked {}

/// A terminal as a reference names it, whatever context the reference
/// carries: `server` is empty for this device's own `terminal:<process>`,
/// or a paired computer's id for its `remote:<server>:terminal:<process>`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TermId {
    pub server: String,
    pub process: String,
}

/// The terminal `reference` names, if it names one (not a launcher). A
/// remote reference whose context won't parse names none.
pub fn term_id(reference: &str) -> Option<TermId> {
    if let Some(rest) = reference.strip_prefix("terminal:") {
        let process = rest.split_once("#ctx=").map_or(rest, |(p, _)| p);
        return real_process(process).map(|process| TermId { server: String::new(), process });
    }
    let remote = crate::computers::panels::parse(reference)?;
    let process = remote.reference.strip_prefix("terminal:")?;
    real_process(process).map(|process| TermId { server: remote.server, process })
}

/// `process` if it names a running terminal rather than the launcher.
fn real_process(process: &str) -> Option<String> {
    (!process.is_empty() && process != "new" && !process.contains(':')).then(|| process.to_owned())
}

/// The right one invocation of the trusted layout has to report a close.
#[derive(Debug)]
pub struct Authorization {
    /// The root layout view it was issued for.
    pub view: u64,
    /// The layout instance's serial when it was issued.
    pub serial: u64,
    /// Every terminal the layout had before: in its root's pane views, kept
    /// off screen and in its kept list.
    pub before: BTreeSet<TermId>,
}

/// What a close branch published on [`CHANNEL`] during one invocation.
#[derive(Debug, Default)]
pub struct Marker {
    /// The references it removed.
    pub references: Vec<String>,
    /// It published more than a channel value may hold, or something that
    /// isn't a list of references: everything it names parks.
    pub refused: bool,
}

impl Marker {
    /// Take one publish of `value` under `key`.
    pub fn add(&mut self, key: &str, value: &str) {
        if key != KEY || value.len() > channels::MAX_VALUE {
            self.refused = true;
            return;
        }
        match serde_json::from_str::<Vec<String>>(value) {
            Ok(references) => self.references.extend(references),
            Err(_) => self.refused = true,
        }
    }

    fn is_empty(&self) -> bool {
        self.references.is_empty() && !self.refused
    }
}

/// An authorized invocation's marker, with the authorization it ran under.
#[derive(Debug)]
pub struct Captured {
    pub auth: Authorization,
    pub marker: Marker,
}

/// The selected layout, if it's the trusted one: the built-in `hal.layouts`
/// (never a user's or project's copy), shown as `hal.layouts/tiling`, and
/// its serial. Not on a headless server, which has no layout to trust.
pub fn trusted_layout(cx: &App) -> Option<u64> {
    if registry::current_layout(cx).as_deref() != Some(TILING) {
        return None;
    }
    let registry = cx.try_global::<PluginRegistry>()?;
    let entry = registry.active(LAYOUTS, cx.global::<UiConfig>())?;
    (entry.origin == Origin::Builtin).then_some(entry.serial).flatten()
}

/// The root layout view on screen, by id, if the trusted layout draws it.
fn root_view(cx: &App) -> Option<u64> {
    let screen = cx.try_global::<Screen>()?;
    screen
        .views
        .iter()
        .find(|v| v.parent.is_none() && v.slot == ROOT_SLOT && v.plugin == LAYOUTS)
        .map(|v| v.id)
}

/// Whether what's being handled now is the user's own, in the window: not
/// `hal` input, not another plugin's request, and affirmatively this
/// computer's own (`provenance`): not a remote view's, whatever it's
/// delivered as, nor from nowhere known.
fn users_own_input() -> bool {
    !drive::synthetic()
        && drive::for_plugin().is_none()
        && registry::remote_origin().is_none()
        && super::provenance::current() == super::provenance::Provenance::Local
}

/// The end-to-end test hook (`hal dev-user-key <command>`): compiled into
/// debug builds only, and honoured only by an instance started with
/// `HAL_TRUSTED_TEST=1` on a disposable data dir under the temporary
/// folder. Never the user's app. Decided once, at startup
/// ([`decide_test_hook`]): the path is resolved then, off any hot path.
#[cfg(debug_assertions)]
pub fn test_hook() -> bool {
    *TEST_HOOK.get_or_init(decide_test_hook)
}

#[cfg(debug_assertions)]
static TEST_HOOK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Settle [`test_hook`] now: called once as the app starts.
#[cfg(debug_assertions)]
pub fn init_test_hook() {
    TEST_HOOK.get_or_init(decide_test_hook);
}

#[cfg(debug_assertions)]
fn decide_test_hook() -> bool {
    if std::env::var("HAL_TRUSTED_TEST").as_deref() != Ok("1") {
        return false;
    }
    let Some(dir) = std::env::var_os("HAL_DATA_DIR") else { return false };
    let temp = [std::path::PathBuf::from("/tmp"), std::env::temp_dir()];
    disposable_dir(std::path::Path::new(&dir), &temp)
}

/// Whether `dir` resolves (links and `..` followed) to a folder inside one
/// of the temporary folders `temp`, not the folder itself.
#[cfg(debug_assertions)]
fn disposable_dir(dir: &std::path::Path, temp: &[std::path::PathBuf]) -> bool {
    let Ok(dir) = dir.canonicalize() else { return false };
    temp.iter().filter_map(|t| t.canonicalize().ok()).any(|t| dir != t && dir.starts_with(&t))
}

/// The authorization for one invocation of the trusted layout through its
/// root view `view`, if the user's own input reaches it now.
fn issue(view: u64, cx: &App) -> Option<Authorization> {
    if !users_own_input() || root_view(cx) != Some(view) {
        return None;
    }
    let serial = trusted_layout(cx)?;
    Some(Authorization { view, serial, before: before_snapshot(cx) })
}

/// Every terminal the layout has that the host can see: its root's pane
/// views as last drawn, what it keeps off screen and its kept list. It can
/// miss one opened since the last frame, which only parks that one.
pub fn before_snapshot(cx: &App) -> BTreeSet<TermId> {
    let mut out = BTreeSet::new();
    if let Some(screen) = cx.try_global::<Screen>() {
        out.extend(screen.views.iter().filter_map(|v| term_id(&v.reference)));
    }
    out.extend(super::screen::offscreen(cx).iter().filter_map(|r| term_id(r)));
    let kept = channels::published(hal_sdk_kept::CHANNEL, None, cx);
    for value in kept.iter().filter(|v| v.plugin == LAYOUTS && v.key == hal_sdk_kept::KEY) {
        if let Ok(references) = serde_json::from_str::<Vec<String>>(&value.value) {
            out.extend(references.iter().filter_map(|r| term_id(r)));
        }
    }
    out
}

/// What `hal_sdk::panes` names the layout's kept list.
mod hal_sdk_kept {
    pub const CHANNEL: &str = "hal.layouts.kept/v1";
    pub const KEY: &str = "kept";
}

/// The window's key handler resolved a key (or the menu bar an item) to
/// command `id`: run it, authorized when it's the trusted layout's.
pub fn run_key_command(id: &str, cx: &mut App) {
    // The window's keys and menu bar (`provenance`).
    let _provenance = super::provenance::enter_local_unless_set();
    let auth = registry::split_qualified(id)
        .filter(|(plugin, _)| *plugin == LAYOUTS)
        .and_then(|_| issue(root_view(cx)?, cx));
    match (auth, registry::split_qualified(id)) {
        (Some(auth), Some((plugin, name))) => {
            let event = t::UiEvent::Command(name.to_owned());
            registry::dispatch_authorized(plugin, None, &event, auth, cx);
        }
        _ => registry::run_command(id, cx),
    }
}

/// The built-in menu bar, whose closes of the trusted layout's run as the
/// user's key (`run_menu_item`).
pub const MENU_BAR: &str = "hal.menu-bar";

/// The trusted layout's closes, as its commands.
const CLOSE_COMMANDS: [&str; 2] = ["hal.layouts/close-pane", "hal.layouts/close-workspace"];

/// Whether `command` is one of the trusted layout's closes.
pub fn menu_closes(command: &str) -> bool {
    CLOSE_COMMANDS.contains(&command)
}

/// The serial of the active built-in menu bar (not a user copy).
pub fn trusted_menu_bar(cx: &App) -> Option<u64> {
    let registry = cx.try_global::<PluginRegistry>()?;
    let entry = registry.active(MENU_BAR, cx.global::<UiConfig>())?;
    (entry.origin == Origin::Builtin).then_some(entry.serial).flatten()
}

/// Menu item `id` was chosen, put in the bar by the instance with serial
/// `from` (if it was the built-in menu bar's). Any plugin can put any
/// command in the bar under a title of its choosing, so only the built-in
/// menu bar's closes, from the instance running now, go as the user's key
/// ([`run_key_command`], which still refuses `hal` input and the rest);
/// everything else is a plain dispatch.
pub fn run_menu_item(id: &str, from: Option<u64>, cx: &mut App) {
    if menu_closes(id) && from.is_some() && from == trusted_menu_bar(cx) {
        run_key_command(id, cx);
    } else {
        registry::run_command(id, cx);
    }
}

/// A click or key on view `view` of `plugin`, delivered with `info`:
/// authorized when it's the trusted layout's root view.
pub fn root_view_input(
    plugin: &str,
    view: u64,
    info: &t::ViewInfo,
    event: t::UiEvent,
    cx: &mut App,
) {
    // This computer's own input, unless a queue set where it came from (`provenance`).
    let _provenance = super::provenance::enter_local_unless_set();
    match issue(view, cx).filter(|_| plugin == LAYOUTS) {
        Some(auth) => registry::dispatch_authorized(plugin, Some(info), &event, auth, cx),
        None => registry::dispatch(plugin, Some(info), event, cx),
    }
}

/// What an authorized invocation captured, once it returned: the
/// references it removed whose terminal was in the before snapshot go on;
/// anything else is dropped, and logged.
pub fn accept(captured: Captured, cx: &mut App) {
    #[cfg(test)]
    tests::ACCEPTED.with_borrow_mut(|seen| seen.push(captured.marker.references.clone()));
    let Captured { auth, marker } = captured;
    if marker.is_empty() {
        return;
    }
    if marker.refused {
        log!("[layout-close] a close marker too big or malformed: what it names stays running");
        return;
    }
    let mut remote = BTreeSet::new();
    let mut local = BTreeSet::new();
    for reference in &marker.references {
        let Some(id) = term_id(reference) else { continue };
        if !auth.before.contains(&id) {
            log!("[layout-close] a closed terminal the layout didn't have before: kept running");
            continue;
        }
        if id.server.is_empty() {
            local.insert(id.process);
        } else {
            remote.insert(id);
        }
    }
    if !remote.is_empty() {
        let recorded = crate::computers::term_close::closed(remote, auth.serial, cx);
        if !recorded.is_empty() {
            cx.default_global::<Evicting>().add(auth.view, recorded);
        }
    }
    if !local.is_empty() {
        local_closed(local, auth.serial, cx);
    }
}

/// This device's user closed these terminals of its own in the trusted
/// layout: B's explicit close. Each settles, then `hal.terminal`'s
/// `local-closed` decides it (`remote::closing::local_closed`); one no
/// computer has shown goes by the terminal plugin's reaper, as always.
/// `serial`: the layout instance the authorization was issued to; the
/// settle is cancelled if another one is the trusted layout meanwhile.
pub fn local_closed(processes: BTreeSet<String>, serial: u64, cx: &mut App) {
    for process in processes {
        crate::remote::closing::local_closed(&process, serial, cx);
    }
}

/// Whether any of this device's own closes ([`local_closed`]) is settling,
/// and so waits on the layout's answers: B's side of stage 2.
pub fn local_waiting(cx: &App) -> bool {
    !crate::remote::closing::local_batch(cx).is_empty()
}

/// The processes of this device's own settling closes to ask the layout
/// about, first in the event's one query (`computers::term_close::check`).
pub fn local_asking(cx: &App) -> Vec<String> {
    let mut asking = crate::remote::closing::local_batch(cx);
    asking.truncate(MAX_ASKED);
    asking
}

/// The layout's answers for [`local_asking`]'s processes, in order (fewer
/// than asked: the rest weren't answered, which counts as there again).
pub fn local_answered(processes: &[String], answers: &[Membership], cx: &mut App) {
    crate::remote::closing::local_answers(processes, answers, cx);
}

/// References whose panes' views go at once, rather than after the minute
/// a layout keeps a view it no longer shows: a paired computer's terminals
/// a close was recorded for, so their unmounts reach it before the close.
/// By the root view the close was authorized in, at most [`MAX_EVICTING`]
/// in all: a window that never draws keeps none past that, and its views
/// stay (B answers retained, the safe side).
#[derive(Default)]
pub struct Evicting(pub std::collections::HashMap<u64, Vec<TermId>>);

impl gpui::Global for Evicting {}

/// The most terminals waiting to be evicted, across root views.
pub const MAX_EVICTING: usize = 256;

/// Tests: root view `view`'s render will drop `ids`.
#[cfg(test)]
pub fn evicting_for_test(view: u64, ids: impl IntoIterator<Item = TermId>, cx: &mut App) {
    cx.default_global::<Evicting>().add(view, ids);
}

impl Evicting {
    /// Root view `view`'s render drops `ids` once it knows its new mounts.
    fn add(&mut self, view: u64, ids: impl IntoIterator<Item = TermId>) {
        self.0.entry(view).or_default().extend(ids);
        let mut excess = self.0.values().map(Vec::len).sum::<usize>().saturating_sub(MAX_EVICTING);
        for list in self.0.values_mut() {
            let n = excess.min(list.len());
            list.drain(..n);
            excess -= n;
        }
        self.0.retain(|_, list| !list.is_empty());
    }
}

/// What root view `view` drops at once (see [`Evicting`]).
pub fn take_evicting(view: u64, cx: &mut App) -> Vec<TermId> {
    if !cx.has_global::<Evicting>() {
        return Vec::new();
    }
    cx.global_mut::<Evicting>().0.remove(&view).unwrap_or_default()
}

/// Whether a slot showing `reference`, not mounted in the frame just built
/// (`mounted`), is one of `evicting`'s: a pane the user closed. One kept
/// off screen with the same terminal (another workspace's) stays.
pub fn evicts(reference: &str, mounted: bool, evicting: &[TermId], offscreen: &[String]) -> bool {
    !mounted
        && offscreen.binary_search_by(|r| r.as_str().cmp(reference)).is_err()
        && term_id(reference).is_some_and(|id| evicting.contains(&id))
}

#[cfg(test)]
#[path = "layout_close_tests.rs"]
mod tests;
