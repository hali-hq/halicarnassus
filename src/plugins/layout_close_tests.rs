use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

use gpui::App;

use super::*;
use crate::plugins::{
    registry::{
        self, PhoneOrigin, PluginEntry, RemoteOrigin,
        tests::{AUTHORIZED, LAYOUT_QUERIES},
    },
    runtime::{Effect, HostState, runtime},
    screen::{Screen, ViewRecord},
};

thread_local! {
    /// How many membership queries ran ([`asked`]).
    pub static QUERIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many calls into the layout completed ([`layout_invoked`]).
    pub static INVOCATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The markers [`accept`] was handed, by their references.
    pub static ACCEPTED: RefCell<Vec<Vec<String>>> = const { RefCell::new(Vec::new()) };
}

const ROOT: u64 = 1;
const SERVER: &str = "0123456789abcdef";

/// `hal.layouts`, from `origin`, as the layout on screen (an inert
/// fixture standing in for it), with its root view drawn. Returns its
/// serial.
fn layout(origin: Origin, cx: &mut App) -> u64 {
    let (entry, serial) = fixture(LAYOUTS, "layouts", origin, cx, |manifest| {
        manifest.layouts = vec![t::SurfaceInfo {
            name: "tiling".into(),
            title: "Tiling".into(),
            description: String::new(),
            window: None,
            form_factors: Vec::new(),
            phone_scope: t::PanelScope::Project,
            icon: None,
            desktop: true,
            computers: false,
            listed: true,
        }];
    });
    cx.set_global(crate::plugins::config::UiConfig::default());
    let mut registry = registry::tests::registry(vec![entry]);
    registry.ready = true;
    cx.set_global(registry);
    let mut screen = Screen::default();
    screen.views = vec![ViewRecord {
        id: ROOT,
        plugin: LAYOUTS.into(),
        surface: "tiling".into(),
        reference: "".into(),
        props: "{}".into(),
        parent: None,
        slot: "layout".into(),
    }];
    cx.set_global(screen);
    serial
}

/// The menu bar, from `origin`, beside the layout (an inert fixture
/// standing in for it). Returns its serial.
fn menu_bar(origin: Origin, cx: &mut App) -> u64 {
    let (entry, serial) = fixture(MENU_BAR, "menu-bar", origin, cx, |_| {});
    cx.global_mut::<registry::PluginRegistry>().entries.push(entry);
    serial
}

/// Plugin `id` (folder `folder`), from `origin`, loaded from the inert
/// fixture with its manifest changed by `edit`, and its serial.
fn fixture(
    id: &str,
    folder: &str,
    origin: Origin,
    cx: &mut App,
    edit: impl FnOnce(&mut t::Manifest),
) -> (PluginEntry, u64) {
    let rt = runtime().unwrap();
    let wasm = include_bytes!("fixtures/compat_probe.wasm");
    let component = wasmtime::component::Component::new(rt.engine(), wasm).unwrap();
    let (mut instance, mut manifest) = rt.instantiate(&component, BTreeMap::new(), cx).unwrap();
    manifest.id = id.into();
    edit(&mut manifest);
    let serial = instance.state().serial;
    let mut entry = PluginEntry::new(folder.into(), origin, None, Default::default());
    entry.manifest = Some(manifest);
    entry.serial = Some(serial);
    entry.generation = 1;
    entry.instance = Some(Rc::new(RefCell::new(instance)));
    (entry, serial)
}

fn remote_origin() -> RemoteOrigin {
    RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 2 }, mount: None }
}

#[test]
fn only_the_users_own_input_on_the_built_in_layouts_root_is_authorized() {
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        use crate::plugins::provenance;
        let serial = layout(Origin::Builtin, cx);
        let auth = provenance::local(|| issue(ROOT, cx)).expect("the user's own key or click");
        assert_eq!(auth.serial, serial);
        // Astra round 6: only affirmatively this computer's own. Not what a
        // remote view set off, even delivered here (no origin: a render's
        // timer), nor what no one marked.
        assert!(provenance::remote(|| issue(ROOT, cx)).is_none(), "remote by provenance");
        assert!(issue(ROOT, cx).is_none(), "from nowhere known");
        let _local = provenance::enter_local();
        assert!(issue(ROOT + 1, cx).is_none(), "another view");
        assert!(drive::as_synthetic(|| issue(ROOT, cx)).is_none(), "`hal keys`, `hal click`");
        assert!(drive::as_plugin(Some("x.y".into()), || issue(ROOT, cx)).is_none(), "a plugin's");
        assert!(registry::as_remote(Some(remote_origin()), || issue(ROOT, cx)).is_none());
    });
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        layout(Origin::User, cx);
        let _local = crate::plugins::provenance::enter_local();
        assert!(issue(ROOT, cx).is_none(), "a user copy of the layout");
    });
}

#[test]
fn only_the_key_handler_and_the_root_view_dispatch_authorized() {
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        layout(Origin::Builtin, cx);
        AUTHORIZED.set(0);
        ACCEPTED.take();
        // A forwarded command, a timer, a popup's callback: plain dispatches.
        registry::run_command("hal.layouts/close-pane", cx);
        registry::dispatch(LAYOUTS, None, t::UiEvent::Timer("t".into()), cx);
        registry::dispatch(LAYOUTS, None, t::UiEvent::Action("tab-close:3:0".into()), cx);
        assert_eq!(AUTHORIZED.get(), 0);
        // `hal keys cmd-w` reaches the key handler as `hal` input.
        drive::as_synthetic(|| run_key_command("hal.layouts/close-pane", cx));
        assert_eq!(AUTHORIZED.get(), 0);
        // Another plugin's command from the key handler.
        run_key_command("hal.terminal/new-terminal", cx);
        assert_eq!(AUTHORIZED.get(), 0);
        // The user's ⌘W, and click on the root view.
        run_key_command("hal.layouts/close-pane", cx);
        assert_eq!(AUTHORIZED.get(), 1);
        let record = cx.global::<Screen>().views[0].clone();
        let info = crate::plugins::screen::DrawnView { record, size: (800., 600.) }.info();
        root_view_input(LAYOUTS, ROOT, &info, t::UiEvent::Action("x".into()), cx);
        assert_eq!(AUTHORIZED.get(), 2);
        // A remote view's input.
        registry::as_remote(Some(remote_origin()), || {
            root_view_input(LAYOUTS, ROOT, &info, t::UiEvent::Action("x".into()), cx)
        });
        assert_eq!(AUTHORIZED.get(), 2);
        assert_eq!(ACCEPTED.take().len(), 2, "each authorized call's marker was read");
    });
}

/// Chooses the native menu item for `command` titled `title`, as `from`
/// put it in the bar, and says how many authorized calls that made.
fn choose(command: &str, title: &str, from: Option<u64>, cx: &mut App) -> usize {
    AUTHORIZED.set(0);
    let item = crate::plugins::menus::command_item(command, title, false, from);
    let gpui::MenuItem::Action { action, .. } = item else { panic!("an action item") };
    let action = action
        .as_any()
        .downcast_ref::<crate::plugins::RunMenuCommand>()
        .expect("a menu item never runs as the user's key itself");
    crate::plugins::run_menu_command(action, cx);
    AUTHORIZED.get()
}

#[test]
fn only_the_built_in_menu_bars_close_closes_like_the_key() {
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        layout(Origin::Builtin, cx);
        let bar = menu_bar(Origin::Builtin, cx);
        assert_eq!(trusted_menu_bar(cx), Some(bar));
        ACCEPTED.take();
        // The menu bar's own Close Pane and Close Workspace.
        assert_eq!(choose(CLOSE_PANE, "Close Pane", Some(bar), cx), 1);
        assert_eq!(choose(CLOSE_WORKSPACE, "Close Workspace", Some(bar), cx), 1);
        assert_eq!(ACCEPTED.take().len(), 2, "each one's marker was read");
        // Another plugin's item for the same command, under any title.
        assert_eq!(choose(CLOSE_WORKSPACE, "Tidy up", None, cx), 0);
        // An item from an instance of the menu bar that's gone.
        assert_eq!(choose(CLOSE_PANE, "Close Pane", Some(bar + 1), cx), 0);
        // The menu bar's other commands.
        assert_eq!(choose("hal.layouts/undo-close", "Reopen", Some(bar), cx), 0);
        // Chosen by `hal`.
        assert_eq!(drive::as_synthetic(|| choose(CLOSE_PANE, "Close Pane", Some(bar), cx)), 0);
        assert!(ACCEPTED.take().is_empty(), "left no marker");
        assert!(channels::published(CHANNEL, None, cx).is_empty());
    });
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        layout(Origin::Builtin, cx);
        let bar = menu_bar(Origin::User, cx);
        assert_eq!(trusted_menu_bar(cx), None, "a user copy of the menu bar");
        assert_eq!(choose(CLOSE_PANE, "Close Pane", Some(bar), cx), 0);
    });
}

/// What the instance with `serial` asks for when it sets a bar with a
/// Close Pane in it, through the host API.
fn set_menus(serial: u64, cx: &mut App) -> Vec<Effect> {
    use crate::plugins::runtime::wit::hal::plugin::host::{self as h, Host};
    let instance = cx
        .global::<registry::PluginRegistry>()
        .entries
        .iter()
        .find(|e| e.serial == Some(serial))
        .and_then(|e| e.instance.clone())
        .unwrap();
    let mut instance = instance.borrow_mut();
    let close = h::MenuCommand { id: CLOSE_PANE.into(), title: Some("Close Pane".into()) };
    let menu = h::Menu { title: "File".into(), items: vec![h::MenuItem::Command(close)] };
    Host::set_menus(instance.state(), vec![menu]);
    std::mem::take(&mut instance.state().effects)
}

/// The bar's menus by who set them.
fn menus_by(cx: &App) -> Vec<Option<u64>> {
    let registry = cx.global::<registry::PluginRegistry>();
    registry.menus_with(cx.global::<UiConfig>()).into_iter().map(|(from, _)| from).collect()
}

#[test]
fn a_copy_of_the_menu_bar_never_lends_its_items_the_built_ins_serial() {
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        layout(Origin::Builtin, cx);
        let state = gpui::AppContext::new(cx, |cx| {
            crate::app_state::AppState::new(None, Default::default(), cx)
        });
        cx.set_global(crate::app_state::AppStateHandle(state));
        let builtin = menu_bar(Origin::Builtin, cx);
        let copy = menu_bar(Origin::User, cx);
        // The user's copy runs, and sets its bar.
        let effects = set_menus(copy, cx);
        registry::apply_effects(MENU_BAR, effects, cx);
        // And sets it again, applied only once it's gone.
        let late = set_menus(copy, cx);
        let entries = &cx.global::<registry::PluginRegistry>().entries;
        let builtin_entry = entries.iter().find(|e| e.serial == Some(builtin)).unwrap();
        assert!(builtin_entry.menus.is_empty(), "the hidden built-in got none of them");
        assert_eq!(menus_by(cx), [Some(copy)]);
        // The copy is removed; the built-in serves again before it sets its own.
        cx.global_mut::<registry::PluginRegistry>().entries.retain(|e| e.serial != Some(copy));
        assert_eq!(trusted_menu_bar(cx), Some(builtin));
        assert!(menus_by(cx).is_empty(), "nothing in the bar is the built-in's");
        // The copy's effect, applied late: dropped.
        registry::apply_effects(MENU_BAR, late, cx);
        assert!(menus_by(cx).is_empty());
        // The built-in sets its own.
        let effects = set_menus(builtin, cx);
        registry::apply_effects(MENU_BAR, effects, cx);
        assert_eq!(menus_by(cx), [Some(builtin)]);
    });
}

const CLOSE_PANE: &str = "hal.layouts/close-pane";
const CLOSE_WORKSPACE: &str = "hal.layouts/close-workspace";

/// The layout's root view as drawn.
fn root_info(cx: &App) -> t::ViewInfo {
    let record = cx.global::<Screen>().views[0].clone();
    crate::plugins::screen::DrawnView { record, size: (800., 600.) }.info()
}

/// A frame: the layout's root and one of its list rows rendered.
fn frame(cx: &mut App) {
    let info = root_info(cx);
    registry::call_to_render(LAYOUTS, cx, |p, s| p.call_render(s, &info)).ok();
    registry::call_to_render(LAYOUTS, cx, |p, s| p.call_render_item(s, &info, "l", "k")).ok();
}

/// An effect cycle calling the layout `calls` times.
fn calls(calls: usize, cx: &mut App) {
    for _ in 0..calls {
        registry::dispatch(LAYOUTS, None, t::UiEvent::Command("next-pane".into()), cx);
    }
}

/// This device's settling closes and the paired computers' closes under way.
fn waiting(cx: &App) -> (usize, usize) {
    (
        crate::remote::closing::local_batch(cx).len(),
        crate::computers::term_close::hooks::intents(cx),
    )
}

/// The layout, answering `no` for every terminal whenever it's asked.
fn stable_no(cx: &mut App) -> u64 {
    let serial = layout(Origin::Builtin, cx);
    crate::remote::membership::tests::BY_STATE.set(Some(Box::new(|| Membership::No)));
    serial
}

#[test]
fn each_call_is_checked_up_to_the_cap_and_frames_ask_nothing() {
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        let serial = stable_no(cx);
        crate::remote::closing::local_closed("t1", serial, cx);
        let remote = TermId { server: SERVER.into(), process: "t2".into() };
        crate::computers::term_close::hooks::record(remote, serial, cx);
    });
    app.update(|cx| {
        QUERIES.set(0);
        for _ in 0..3 {
            frame(cx);
        }
    });
    app.update(|cx| {
        assert_eq!(QUERIES.get(), 0, "idle frames scan nothing");
        calls(1, cx);
    });
    app.update(|cx| {
        assert_eq!(QUERIES.get(), 1, "one call, one scan");
        calls(3, cx);
    });
    app.update(|cx| {
        assert_eq!(QUERIES.get(), 4, "each call's state is scanned");
        assert_eq!(waiting(cx), (1, 1), "the layout has neither: both wait on");
    });
    // The run loop turns: a new budget.
    app.run_until_parked();
    app.update(|cx| {
        QUERIES.set(0);
        // Eight calls, and a ninth queued behind the checks (a helper
        // plugin's effect, say): all one turn.
        calls(usize::from(MAX_SCANS) - 1, cx);
        cx.defer(|cx| cx.defer(|cx| calls(2, cx)));
    });
    app.update(|cx| {
        assert_eq!(QUERIES.get(), usize::from(MAX_SCANS), "the cap");
        assert_eq!(waiting(cx), (0, 0), "past it, what was pending only detaches");
    });
    app.run_until_parked();
    app.update(|cx| {
        // Nothing waiting: nothing to scan.
        QUERIES.set(0);
        calls(3, cx);
    });
    app.update(|_| assert_eq!(QUERIES.get(), 0, "nothing waiting scans nothing"));
    app.run_until_parked();
    app.update(|cx| {
        // A close, then a frame before the cycle is done: the frame checks
        // the state first (a render can drop a removed thread's tabs).
        let serial = trusted_layout(cx).unwrap();
        crate::remote::closing::local_closed("t3", serial, cx);
        calls(1, cx);
        frame(cx);
        assert_eq!(QUERIES.get(), 1, "checked before the render");
    });
    app.update(|cx| {
        assert_eq!(QUERIES.get(), 1, "and not again when the cycle ends");
        assert_eq!(waiting(cx), (1, 0));
        crate::remote::membership::tests::BY_STATE.take();
    });
}

#[test]
fn the_users_close_and_the_broadcasts_after_it_leave_the_close_to_settle() {
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        let serial = stable_no(cx);
        QUERIES.set(0);
        // ⌘W on a pane with this device's terminal t1: the layout's marker
        // is accepted as `dispatch_authorized` does...
        let before = [TermId { server: String::new(), process: "t1".into() }].into();
        let auth = Authorization { view: ROOT, serial, before };
        let mut marker = Marker::default();
        marker.add(KEY, r#"["terminal:t1"]"#);
        accept(Captured { auth, marker }, cx);
        layout_invoked(LAYOUTS, cx);
        // ...then the host events it caused reach the layout in the same cycle.
        for _ in 0..2 {
            registry::deliver(LAYOUTS, &t::HostEvent::NotificationsChanged, cx).ok();
        }
    });
    app.update(|cx| {
        assert_eq!(QUERIES.get(), 3, "the close's state and each broadcast's");
        assert_eq!(
            crate::remote::closing::local_batch(cx),
            ["t1"],
            "the close settles on to end the shell, rather than only detaching"
        );
        crate::remote::membership::tests::BY_STATE.take();
    });
}

#[test]
fn a_terminal_put_back_then_lost_in_one_batch_is_still_seen_back() {
    use crate::remote::membership::tests as asked;
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        let serial = layout(Origin::Builtin, cx);
        let state = gpui::AppContext::new(cx, |cx| {
            crate::app_state::AppState::new(None, Default::default(), cx)
        });
        cx.set_global(crate::app_state::AppStateHandle(state));
        crate::remote::closing::local_closed("t1", serial, cx);
        crate::computers::term_close::hooks::record(
            TermId { server: SERVER.into(), process: "t2".into() },
            serial,
            cx,
        );
    });
    app.update(|cx| {
        assert_eq!(crate::remote::closing::local_batch(cx), ["t1"]);
        assert_eq!(crate::computers::term_close::hooks::intents(cx), 1);
        // One batch of effects: ⌘Z puts both terminals back, then the
        // host closes the restored pane (`host::close`) and loses them.
        // The layout has them while ⌘Z's is its last call.
        INVOCATIONS.set(0);
        asked::BY_STATE.set(Some(Box::new(|| match INVOCATIONS.get() {
            1 => Membership::Yes,
            _ => Membership::No,
        })));
        // The user's own key (`run_key_command` marks it Local).
        let _local = crate::plugins::provenance::enter_local();
        registry::apply_effects(
            LAYOUTS,
            vec![
                Effect::RunCommand("hal.layouts/undo-close".into()),
                Effect::Close("terminal:t1".into()),
            ],
            cx,
        );
    });
    app.update(|cx| {
        asked::BY_STATE.take();
        assert!(crate::remote::closing::local_batch(cx).is_empty(), "this device's close is off");
        assert_eq!(crate::computers::term_close::hooks::intents(cx), 0, "so is the remote one");
    });
}

#[test]
fn a_trap_reports_no_close() {
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        layout(Origin::Builtin, cx);
        let instance = registry::instance(LAYOUTS, cx).unwrap();
        instance.borrow_mut().dev_poison();
        ACCEPTED.take();
        run_key_command("hal.layouts/close-pane", cx);
        assert!(ACCEPTED.take().is_empty());
        assert!(instance.borrow_mut().state().close_auth.is_none(), "not left for a later call");
    });
}

#[test]
fn the_marker_is_never_an_effect_nor_channel_state() {
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        use crate::plugins::runtime::wit::hal::plugin::host::Host;
        let mut host = HostState::new(Default::default(), cx as *mut App, None);
        host.plugin_id = LAYOUTS.into();
        let value = r#"["terminal:t1"]"#.to_owned();
        // Outside an authorized call: dropped.
        Host::publish(&mut host, CHANNEL.into(), KEY.into(), value.clone()).unwrap();
        assert!(host.effects.is_empty());
        assert!(host.close_marker.references.is_empty());
        // Under one: kept on the instance, still no effect.
        host.close_auth =
            Some(Authorization { view: ROOT, serial: host.serial, before: BTreeSet::new() });
        Host::publish(&mut host, CHANNEL.into(), KEY.into(), value).unwrap();
        assert!(host.effects.is_empty());
        assert_eq!(host.close_marker.references, ["terminal:t1"]);
        // Too big: everything it names parks.
        let big = serde_json::to_string(&vec!["x".repeat(1024); 80]).unwrap();
        Host::publish(&mut host, CHANNEL.into(), KEY.into(), big).unwrap();
        assert!(host.close_marker.refused);
        // An effect that somehow got through never lands in the store.
        channels::apply(LAYOUTS, (host.serial, 1), CHANNEL, KEY, r#"["terminal:t1"]"#, cx);
        assert!(channels::published(CHANNEL, None, cx).is_empty());
    });
}

#[test]
fn only_closed_terminals_from_the_before_snapshot_are_accepted() {
    let remote = |p: &str| TermId { server: SERVER.into(), process: p.into() };
    let reference = |p: &str| format!("remote:{SERVER}:terminal:{p}#ctx={{\"project\":\"/p\"}}");
    assert_eq!(term_id(&reference("t1")), Some(remote("t1")));
    assert_eq!(term_id(&format!("remote:{SERVER}:terminal:new")), None, "a launcher");
    assert_eq!(term_id(&format!("remote:{SERVER}:terminal:t1#ctx={{bad")), None);
    assert_eq!(
        term_id("terminal:t2#ctx={}"),
        Some(TermId { server: String::new(), process: "t2".into() })
    );
    let mut marker = Marker::default();
    marker.add(KEY, "{\"not\":\"a list\"}");
    assert!(marker.refused);
    let mut marker = Marker::default();
    marker.add("other", "[]");
    assert!(marker.refused);
}

#[test]
fn a_membership_answer_must_match_what_was_asked() {
    use Membership::*;
    assert_eq!(parse_answer("yes no unsure", 3), Some(vec![Yes, No, Unsure]));
    assert_eq!(parse_answer("yes no", 3), None);
    assert_eq!(parse_answer("yes maybe", 2), None);
    assert_eq!(parse_answer("", 0), Some(vec![]));
}

#[test]
fn the_quiet_query_asks_only_the_built_in_layout_and_applies_nothing() {
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        layout(Origin::User, cx);
        let asked = [(SERVER.to_owned(), "t1".to_owned())];
        assert_eq!(registry::query_layout(&asked, cx), [Membership::Unsure], "a user copy");
    });
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        layout(Origin::Builtin, cx);
        let asked = [(SERVER.to_owned(), "t1".to_owned())];
        LAYOUT_QUERIES.set(0);
        // No window here, as while one opens: unsure, without a call.
        assert_eq!(registry::query_layout(&asked, cx), [Membership::Unsure]);
        assert_eq!(LAYOUT_QUERIES.get(), 1);
        assert!(registry::query_layout(&[], cx).is_empty());
        let too_many = vec![asked[0].clone(); MAX_ASKED + 1];
        assert!(registry::query_layout(&too_many, cx).iter().all(|m| *m == Membership::Unsure));
    });
}

#[test]
fn a_close_goes_on_only_for_terminals_the_layout_had_before() {
    use crate::computers::{panels, term_close};
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        let reference =
            |p: &str| format!("remote:{SERVER}:terminal:{p}#ctx={{\"project\":\"/p\"}}");
        let access =
            panels::TermAccess { input: true, create: false, close: true, boot: Some("r".into()) };
        panels::set_terminal_access(SERVER, access, cx);
        term_close::hold(SERVER, "t1", Some(1), Some("r"), cx);
        term_close::hold(SERVER, "t2", Some(1), Some("r"), cx);
        let before = BTreeSet::from([TermId { server: SERVER.into(), process: "t1".into() }]);
        let mut marker = Marker::default();
        let closed = vec![reference("t1"), reference("t2"), "file:/x".to_owned()];
        marker.add(KEY, &serde_json::to_string(&closed).unwrap());
        accept(Captured { auth: Authorization { view: ROOT, serial: 3, before }, marker }, cx);
        let intents = &cx.global::<term_close::Closes>();
        let processes: Vec<&str> =
            intents.intents_for_test().iter().map(|i| i.id.process.as_str()).collect();
        assert_eq!(processes, ["t1"], "t2 wasn't in the layout before");
        let t1 = TermId { server: SERVER.into(), process: "t1".into() };
        assert_eq!(take_evicting(ROOT, cx), [t1], "for the root view it was closed in");
    });
}

#[test]
fn a_closed_pane_goes_once_the_frame_without_it_is_built() {
    let id = |p: &str| TermId { server: SERVER.into(), process: p.into() };
    let reference = |p: &str| format!("remote:{SERVER}:terminal:{p}#ctx={{\"project\":\"/p\"}}");
    let evicting = [id("t1")];
    // Not mounted in the frame just built: gone, whatever its context says.
    assert!(evicts(&reference("t1"), false, &evicting, &[]));
    assert!(evicts(&format!("remote:{SERVER}:terminal:t1"), false, &evicting, &[]));
    // Still mounted (another pane shows it), or kept off screen: stays.
    assert!(!evicts(&reference("t1"), true, &evicting, &[]));
    assert!(!evicts(&reference("t1"), false, &evicting, &[reference("t1")]));
    // Another terminal stays.
    assert!(!evicts(&reference("t2"), false, &evicting, &[]));
}

#[test]
fn evictions_go_to_the_root_view_they_were_closed_in_and_stay_bounded() {
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        let id = |p: String| TermId { server: SERVER.into(), process: p };
        cx.default_global::<Evicting>().add(1, [id("a".into())]);
        cx.default_global::<Evicting>().add(2, (0..MAX_EVICTING + 10).map(|n| id(n.to_string())));
        let total: usize = cx.global::<Evicting>().0.values().map(Vec::len).sum();
        assert_eq!(total, MAX_EVICTING, "a window that never draws keeps no more");
        assert!(take_evicting(3, cx).is_empty(), "another root view's render takes nothing");
        assert_eq!(take_evicting(2, cx).len(), MAX_EVICTING - take_evicting(1, cx).len());
    });
}

#[test]
fn only_a_folder_inside_the_temporary_folder_is_disposable() {
    let temp = std::env::temp_dir().join(format!("hal-hook-{}", std::process::id()));
    let inside = temp.join("data");
    std::fs::create_dir_all(&inside).unwrap();
    let temps = [temp.clone()];
    assert!(disposable_dir(&inside, &temps));
    assert!(!disposable_dir(&temp, &temps), "not the temporary folder itself");
    // `..` resolves before it's compared: this is the temporary folder's parent.
    assert!(!disposable_dir(&inside.join("../.."), &temps));
    assert!(!disposable_dir(&temp.join("missing"), &temps), "a folder that isn't there");
    std::fs::remove_dir_all(&temp).unwrap();
}
