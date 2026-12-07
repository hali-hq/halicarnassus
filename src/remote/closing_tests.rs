//! The host's half of closing a terminal from a paired computer: the steps
//! before the terminal plugin decides, what it's told, and this computer's
//! own closes. The terminal plugin is a fake here that answers in its words
//! (its rules are tested in `plugins/terminal`).

use std::{cell::RefCell, collections::HashMap};

use super::*;
use crate::{
    plugins::config::UiConfig,
    remote::{
        Conn,
        membership::tests::{ASKED, answer},
        server::{Outbox, Via},
    },
};

/// What the fake terminal plugin answers, and what it was asked.
/// The fake plugin's answer to a method and its arguments.
type Answer = Box<dyn FnMut(&str, &[String]) -> Result<String, String>>;

struct Fake {
    builtin: bool,
    /// The built-in terminal instance's serial.
    serial: u64,
    /// The terminal plugin's generation (its loads).
    generation: u64,
    mount: bool,
    calls: Vec<(String, Vec<String>)>,
    /// The provenance each call ran with.
    provenance: Vec<crate::plugins::provenance::Provenance>,
    answer: Answer,
}

thread_local! {
    static FAKE: RefCell<Option<Fake>> = const { RefCell::new(None) };
}

pub(super) fn fake_call(method: &str, args: &[String]) -> Option<Result<String, String>> {
    FAKE.with_borrow_mut(|fake| {
        let fake = fake.as_mut()?;
        fake.calls.push((method.to_owned(), args.to_vec()));
        fake.provenance.push(crate::plugins::provenance::current());
        Some((fake.answer)(method, args))
    })
}

pub(super) fn fake_builtin() -> Option<bool> {
    FAKE.with_borrow(|f| f.as_ref().map(|f| f.builtin))
}

pub(super) fn fake_generation() -> Option<u64> {
    FAKE.with_borrow(|f| f.as_ref().map(|f| f.generation))
}

pub(super) fn fake_serial() -> u64 {
    FAKE.with_borrow(|f| f.as_ref().map_or(0, |f| f.serial))
}

pub(super) fn fake_mount() -> Option<bool> {
    FAKE.with_borrow(|f| f.as_ref().map(|f| f.mount))
}

fn fake(answer: impl FnMut(&str, &[String]) -> Result<String, String> + 'static) {
    FAKE.with_borrow_mut(|f| {
        *f = Some(Fake {
            builtin: true,
            serial: 1,
            generation: 1,
            mount: true,
            calls: Vec::new(),
            provenance: Vec::new(),
            answer: Box::new(answer),
        });
    });
}

fn set_access(builtin: bool, mount: bool) {
    FAKE.with_borrow_mut(|f| {
        let f = f.as_mut().unwrap();
        (f.builtin, f.mount) = (builtin, mount);
    });
}

/// The calls since the last look, without `computer-devices`.
fn calls() -> Vec<(String, Vec<String>)> {
    FAKE.with_borrow_mut(|f| std::mem::take(&mut f.as_mut().unwrap().calls))
        .into_iter()
        .filter(|(m, _)| m != DEVICES)
        .collect()
}

fn app() -> gpui::TestAppContext {
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        cx.set_global(UiConfig::default());
        cx.set_global(registry::PluginRegistry::default());
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        cx.set_global(Remote::new(tx));
        views::init(cx);
    });
    answer(None);
    app
}

/// Connection `conn` of a new device paired as a computer, granted
/// `features` (pruned as a host would). Its device.
fn connect(conn: u64, features: &[proto::Feature], cx: &mut App) -> String {
    let kind = crate::remote::devices::Kind::Computer;
    let device =
        SHARED.devices.peek().get_or_insert_with(Default::default).add("Device", 1, kind).id;
    let mut features = features.to_vec();
    proto::Feature::prune(&mut features);
    let (outbox, _rx, _) = Outbox::detached();
    cx.global_mut::<Remote>().conns.insert(
        conn,
        Conn {
            via: Via::Lan,
            device: device.clone(),
            mode: proto::Mode::Full,
            out: outbox,
            open: HashMap::new(),
            granted: crate::remote::rich::Granted::of(&features),
        },
    );
    device
}

/// What a stage-1 computer asks for: no closing.
fn stage_one() -> Vec<proto::Feature> {
    proto::Feature::ALL.into_iter().filter(|f| *f != proto::Feature::TerminalClose).collect()
}

fn id(n: u32) -> String {
    format!("{n:032x}")
}

fn asked(close: u32, generation: u64) -> Asked {
    Asked {
        close: id(close),
        process: "term-1".into(),
        generation,
        boot: crate::handoff::boot_id().to_owned(),
    }
}

fn context(process: &str) -> String {
    serde_json::to_string(&views::HoldContext {
        plugin: TERMINAL_PLUGIN.into(),
        surface: TERMINAL_PANE.into(),
        reference: format!("terminal:{process}"),
        project: None,
        thread: None,
    })
    .unwrap()
}

/// A fake that holds generation `held` on `term-1` and decides `decided`.
fn holding(held: u64, decided: &'static str) {
    let ctx = context("term-1");
    fake(move |method, args| match (method, args.first().map(String::as_str)) {
        (CLOSE, Some("check")) => Ok(format!("hold {held}\n{ctx}")),
        (CLOSE, Some("decide")) => Ok(decided.to_owned()),
        _ => Ok(String::new()),
    });
}

#[test]
fn requests_that_stop_before_deciding_change_nothing() {
    let app = app();
    app.update(|cx| {
        let _ = connect(1, &proto::Feature::ALL, cx);
        holding(3, "closed ");
        // Bounds: never reaches the plugin.
        let mut bad = asked(1, 3);
        bad.close = "short".into();
        assert_eq!(close(1, &bad, cx), Err(errors::MALFORMED.into()));
        let mut long = asked(1, 3);
        long.process = "p".repeat(wire::MAX_PROCESS + 1);
        assert_eq!(close(1, &long, cx), Err(errors::MALFORMED.into()));
        assert!(calls().is_empty());
        // A stage-1 computer (not granted closing).
        let _ = connect(2, &stage_one(), cx);
        assert_eq!(close(2, &asked(1, 3), cx), Err(errors::NOT_GRANTED.into()));
        assert_eq!(status(2, &id(1), cx), Err(errors::NOT_GRANTED.into()));
        assert!(calls().is_empty());
        // Another run of this computer.
        let mut old = asked(1, 3);
        old.boot = "another-run".into();
        assert_eq!(close(1, &old, cx), Err(errors::RESTARTED.into()));
        // Not the current hold.
        assert_eq!(close(1, &asked(1, 2), cx), Err(errors::STALE.into()));
        let checks = calls();
        assert!(checks.iter().all(|(m, a)| m == CLOSE && a[0] == "check"), "{checks:?}");
    });
}

#[test]
fn a_recorded_answer_comes_back_before_the_boot_and_hold_checks() {
    let app = app();
    app.update(|cx| {
        let device = connect(1, &proto::Feature::ALL, cx);
        fake(|_, args| match args.first().map(String::as_str) {
            Some("check") => Ok("stored retained shown".into()),
            Some("status") => Ok("stored closed ".into()),
            _ => Ok(String::new()),
        });
        let mut old = asked(1, 9);
        old.boot = "another-run".into();
        let stored = proto::Response::TerminalClosed {
            outcome: CloseOutcome::Retained,
            why: Some(RetainedWhy::Shown),
        };
        assert_eq!(close(1, &old, cx), Ok(stored));
        let check = &calls()[0];
        // The device is the connection's, whatever was asked.
        assert_eq!(check.1[..4], ["check".to_owned(), device, id(1), "term-1".into()]);
        let closed = proto::Response::TerminalClosed { outcome: CloseOutcome::Closed, why: None };
        assert_eq!(status(1, &id(1), cx), Ok(closed));
        fake(|_, _| Ok("mismatch".into()));
        assert_eq!(close(1, &asked(1, 9), cx), Err(errors::MISMATCH.into()));
        fake(|_, _| Ok("unknown".into()));
        assert_eq!(status(1, &id(1), cx), Err(errors::UNKNOWN.into()));
    });
}

#[test]
fn stops_and_status_queries_are_rate_limited_but_decisions_never() {
    let app = app();
    app.update(|cx| {
        let _ = connect(1, &proto::Feature::ALL, cx);
        holding(3, "retained unsure");
        for _ in 0..STOPS_PER_MINUTE {
            assert_eq!(close(1, &asked(1, 2), cx), Err(errors::STALE.into()));
        }
        assert_eq!(close(1, &asked(1, 2), cx), Err(errors::RATE.into()));
        // Over the limit, a status query doesn't reach the plugin.
        let _ = calls();
        assert_eq!(status(1, &id(1), cx), Err(errors::RATE.into()));
        assert!(calls().is_empty(), "the plugin wasn't asked");
        // A burst of refused requests isn't kept: the window stays bounded.
        for _ in 0..1000 {
            assert_eq!(close(1, &asked(1, 2), cx), Err(errors::RATE.into()));
        }
        let device = device_of(1, cx).unwrap();
        assert_eq!(closing(cx).stops[&device].len(), STOPS_PER_MINUTE);
        // A valid close still decides.
        let decided = close(1, &asked(1, 3), cx).unwrap();
        assert!(matches!(decided, proto::Response::TerminalClosed { .. }));
        // Another device has its own count.
        let _ = connect(2, &proto::Feature::ALL, cx);
        assert_eq!(close(2, &asked(1, 2), cx), Err(errors::STALE.into()));
    });
}

#[test]
fn a_valid_close_tells_the_plugin_everything_it_decides_by() {
    let app = app();
    app.update(|cx| {
        let device = connect(1, &proto::Feature::ALL, cx);
        let _ = connect(2, &proto::Feature::ALL, cx);
        holding(3, "retained shown");
        answer(Some(Membership::No));
        // Another computer's pane shows it.
        views::test_terminal_pane(2, 5, "term-1", false, cx);
        let decided = close(1, &asked(1, 3), cx).unwrap();
        assert_eq!(
            decided,
            proto::Response::TerminalClosed {
                outcome: CloseOutcome::Retained,
                why: Some(RetainedWhy::Shown)
            }
        );
        let decide = calls().pop().unwrap();
        let boot = crate::handoff::boot_id().to_owned();
        let expected = ["decide", &device, &id(1), "term-1", "3", &boot, "ok", "no", "1", "0"];
        assert_eq!(decide.1, expected.map(str::to_owned));
        assert_eq!(ASKED.with_borrow(Clone::clone), [(String::new(), "term-1".to_owned())]);
        // Its own other connection shows it too.
        let (outbox, _rx, _) = Outbox::detached();
        let mine = Conn {
            via: Via::Lan,
            device: device.clone(),
            mode: proto::Mode::Full,
            out: outbox,
            open: HashMap::new(),
            granted: crate::remote::rich::Granted::of(&proto::Feature::ALL),
        };
        cx.global_mut::<Remote>().conns.insert(3, mine);
        views::test_terminal_pane(3, 5, "term-1", false, cx);
        close(1, &asked(2, 3), cx).unwrap();
        assert_eq!(calls().pop().unwrap().1[8..], ["1".to_owned(), "1".to_owned()]);
    });
}

/// A close runs inside a remote request (Remote), but the host's own call
/// to the built-in terminal is raised to Local, so its decision can end the
/// shell. Were it not, every remote close would quietly become a detach. A
/// user's copy isn't raised: it keeps the request's Remote.
#[test]
fn a_remote_requests_close_reaches_the_builtin_as_local() {
    use crate::plugins::provenance::{Captured, Provenance};
    let app = app();
    app.update(|cx| {
        let _ = connect(1, &proto::Feature::ALL, cx);
        holding(3, "retained shown");
        answer(Some(Membership::No));
        let ran = |cx: &mut App, n: u32| {
            FAKE.with_borrow_mut(|f| f.as_mut().unwrap().provenance.clear());
            calls();
            Captured::REMOTE.run(|| close(1, &asked(n, 3), cx)).unwrap();
            let provenance =
                FAKE.with_borrow_mut(|f| std::mem::take(&mut f.as_mut().unwrap().provenance));
            let methods = FAKE.with_borrow_mut(|f| std::mem::take(&mut f.as_mut().unwrap().calls));
            methods
                .into_iter()
                .zip(provenance)
                .filter(|((m, _), _)| m == CLOSE)
                .map(|(_, p)| p)
                .collect::<Vec<_>>()
        };
        let builtin = ran(cx, 1);
        assert!(
            !builtin.is_empty() && builtin.iter().all(|p| *p == Provenance::Local),
            "{builtin:?}"
        );
        set_access(false, true);
        let copy = ran(cx, 2);
        assert!(!copy.is_empty() && copy.iter().all(|p| *p == Provenance::Remote), "{copy:?}");
    });
}

#[test]
fn without_live_access_it_is_not_offered_and_the_layout_isnt_asked() {
    let app = app();
    app.update(|cx| {
        let _ = connect(1, &proto::Feature::ALL, cx);
        answer(Some(Membership::No));
        for (builtin, mount) in [(false, true), (true, false)] {
            holding(3, "not_offered ");
            set_access(builtin, mount);
            let decided = close(1, &asked(1, 3), cx).unwrap();
            let not =
                proto::Response::TerminalClosed { outcome: CloseOutcome::NotOffered, why: None };
            assert_eq!(decided, not);
            let decide = calls().pop().unwrap();
            assert_eq!(decide.1[6..8], ["denied".to_owned(), "unsure".to_owned()]);
        }
        assert!(ASKED.with_borrow(Vec::is_empty));
        // A context for another terminal (or a launcher) isn't this one's.
        let other = context("term-2");
        fake(move |_, args| match args.first().map(String::as_str) {
            Some("check") => Ok(format!("hold 3\n{other}")),
            _ => Ok("not_offered ".into()),
        });
        close(1, &asked(1, 3), cx).unwrap();
        assert_eq!(calls().pop().unwrap().1[6], "denied");
    });
}

#[test]
fn holds_come_only_from_a_root_terminal_pane_on_a_connection_that_may_close() {
    let app = app();
    app.update(|cx| {
        fake(|method, _| Ok(if method == HOLD { "7".into() } else { String::new() }));
        let device = connect(1, &proto::Feature::ALL, cx);
        views::test_terminal_pane(1, 1, "term-1", false, cx);
        assert_eq!(hold(1, 1, "term-1", cx), Ok(Some(7)));
        let held = calls().pop().unwrap();
        assert_eq!(held.0, HOLD);
        assert_eq!(held.1[..2], [device, "term-1".to_owned()]);
        assert_eq!(held.1[2], context("term-1"));
        // In another view's slot: a live view, never a hold.
        views::test_terminal_pane(1, 2, "term-1", true, cx);
        assert_eq!(hold(1, 2, "term-1", cx), Ok(None));
        // Another plugin's panel showing the terminal.
        views::test_terminal_view(1, 3, "hal.other", &["term-1"], &[], cx);
        assert_eq!(hold(1, 3, "term-1", cx), Ok(None));
        // A pane showing another terminal.
        assert_eq!(hold(1, 1, "term-2", cx), Ok(None));
        // Not the built-in terminal plugin.
        set_access(false, true);
        assert_eq!(hold(1, 1, "term-1", cx), Ok(None));
        set_access(true, true);
        // A stage-1 computer: attaching still works, with no hold.
        let _ = connect(2, &stage_one(), cx);
        views::test_terminal_pane(2, 1, "term-1", false, cx);
        assert_eq!(hold(2, 1, "term-1", cx), Ok(None));
        // The plugin with no room: none.
        fake(|_, _| Ok(String::new()));
        assert_eq!(hold(1, 1, "term-1", cx), Ok(None));
        assert!(calls().iter().all(|(m, _)| m == HOLD));
    });
}

/// A stage-1 computer's views pin too (attached or not), by the device the
/// connection is.
#[test]
fn any_computers_pane_pins_by_its_device() {
    let app = app();
    app.update(|cx| {
        fake(|_, _| Ok("pinned".into()));
        let device = connect(2, &stage_one(), cx);
        assert_eq!(pin(2, "term-1", cx), Pinned::Saved(1));
        assert_eq!(calls(), [(PIN.to_owned(), vec![device, "term-1".to_owned()])]);
        // A plugin that isn't there: tried again later.
        fake(|_, _| Err("not loaded".into()));
        assert_eq!(pin(2, "term-1", cx), Pinned::Unsaved);
        assert_eq!(pin(99, "term-1", cx), Pinned::Unsaved, "no such connection");
    });
}

/// Re-review M3: an attach whose hold (a rotation, say) the terminal
/// plugin couldn't save is refused and undone, so the device's older hold
/// stays its only right to close; one with no room attaches without a hold.
#[test]
fn an_attach_whose_hold_isnt_saved_is_undone() {
    let process = "term-hold-unsaved";
    let opts = crate::plugins::runtime::t::SpawnOptions {
        command: vec!["sleep".into(), "30".into()],
        cwd: std::env::temp_dir().display().to_string(),
        env: Vec::new(),
        pty: Some((10, 40)),
    };
    crate::processes::global().spawn(TERMINAL_PLUGIN, process, opts).unwrap();
    let app = app();
    app.update(|cx| {
        let _ = connect(1, &proto::Feature::ALL, cx);
        views::test_terminal_pane(1, 1, process, false, cx);
        fake(|method, _| Ok(if method == HOLD { "unsaved".into() } else { String::new() }));
        assert_eq!(attach(1, 1, process, cx), Err(HOLD_UNSAVED.into()));
        assert_eq!(
            crate::remote::terminals::handles(cx).iter().filter(|h| h.1 == 1).count(),
            0,
            "undone"
        );
        // No room: attached all the same, without a hold.
        fake(|_, _| Ok(String::new()));
        let attached = attach(1, 1, process, cx).unwrap();
        assert!(matches!(attached, proto::Response::TerminalAttached { hold: None, .. }));
        assert_eq!(crate::remote::terminals::handles(cx).iter().filter(|h| h.1 == 1).count(), 1);
    });
    crate::processes::global().forget(TERMINAL_PLUGIN, process);
}

/// A real PTY of the terminal plugin's, and whether it's still running.
fn shell(process: &'static str) -> impl Fn() -> bool {
    let opts = crate::plugins::runtime::t::SpawnOptions {
        command: vec!["sleep".into(), "30".into()],
        cwd: std::env::temp_dir().display().to_string(),
        env: Vec::new(),
        pty: Some((10, 40)),
    };
    crate::processes::global().spawn(TERMINAL_PLUGIN, process, opts).unwrap();
    move || {
        crate::processes::global()
            .list(TERMINAL_PLUGIN)
            .iter()
            .any(|p| p.id == process && p.running)
    }
}

/// An app whose plugins' events go to a stand-in handler: a timer ends
/// `process` of the plugin it fires for, as a plugin's own process-kill
/// would; any other event sets the timer `timer` (instance serial and
/// token) holds.
fn timed_app(
    process: &'static str,
    timer: std::rc::Rc<RefCell<(u64, String)>>,
) -> gpui::TestAppContext {
    use crate::plugins::{
        registry::tests::HANDLER,
        runtime::{Effect, HostState, t},
    };
    let app = app();
    app.update(|cx| {
        let state = gpui::AppContext::new(cx, |cx| {
            crate::app_state::AppState::new(None, Default::default(), cx)
        });
        cx.set_global(crate::app_state::AppStateHandle(state));
    });
    HANDLER.with_borrow_mut(|h| {
        *h = Some(Box::new(move |plugin, event, cx| match event {
            t::UiEvent::Timer(_) => {
                let mut host = HostState::new(Default::default(), cx as *mut App, None);
                plugin.clone_into(&mut host.plugin_id);
                crate::processes::kill(&mut host, process, Some(libc::SIGKILL));
                Vec::new()
            }
            _ => {
                let (serial, token) = timer.borrow().clone();
                vec![Effect::SetTimer(serial, 1, token)]
            }
        }));
    });
    app
}

fn fire_timers(app: &gpui::TestAppContext) {
    app.run_until_parked();
    app.executor().advance_clock(std::time::Duration::from_millis(5));
    app.run_until_parked();
}

fn remote() -> crate::plugins::registry::RemoteOrigin {
    use crate::plugins::registry::{PhoneOrigin, RemoteOrigin};
    RemoteOrigin { origin: PhoneOrigin { conn: 2, view: 5 }, mount: None }
}

/// Round 3: a remote view's event that sets a timer (a delayed action)
/// can't end a shell when it fires: the timer keeps the view's provenance.
/// Only the built-in terminal's own reaper round runs as this computer's,
/// and not once a customized terminal plugin runs in its place.
#[test]
fn a_remote_events_delayed_action_never_ends_a_shell() {
    use crate::plugins::{
        registry::{as_remote, dispatch, tests::HANDLER},
        runtime::t,
    };
    let running = shell("term-timer-1");
    let timer = std::rc::Rc::new(RefCell::new((1, String::new())));
    let app = timed_app("term-timer-1", timer.clone());
    let click = |builtin: bool, token: &str| {
        timer.borrow_mut().1 = token.to_owned();
        app.update(|cx| {
            fake(|_, _| Ok(String::new()));
            set_access(builtin, true);
            as_remote(Some(remote()), || {
                dispatch(TERMINAL_PLUGIN, None, t::UiEvent::Action("later".into()), cx);
            });
        });
        fire_timers(&app);
    };
    // Any timer of its own: the shell stays.
    click(true, "focus:7");
    assert!(running(), "a delayed action keeps the remote provenance");
    // A reaper round of a customized terminal plugin: the same.
    click(false, "reap:1");
    assert!(running(), "only the built-in's reaper runs as this computer's");
    // The built-in's round, but a customized plugin, or another built-in
    // instance, runs by the time it fires: the same.
    for swap in
        [|| set_access(false, true), || FAKE.with_borrow_mut(|f| f.as_mut().unwrap().serial = 2)]
    {
        timer.borrow_mut().1 = "reap:2".to_owned();
        app.update(|cx| {
            fake(|_, _| Ok(String::new()));
            as_remote(Some(remote()), || {
                dispatch(TERMINAL_PLUGIN, None, t::UiEvent::Action("later".into()), cx);
            });
        });
        app.run_until_parked();
        swap();
        fire_timers(&app);
        assert!(running(), "rechecked when it fires");
    }
    // The built-in's own reaper round: its own (it ends only what nothing
    // protects).
    click(true, "reap:1");
    crate::processes::eventually("the reaper's kill", || !running());
    HANDLER.with_borrow_mut(|h| *h = None);
    crate::processes::global().forget(TERMINAL_PLUGIN, "term-timer-1");
}

/// Round 4: a timer a remote view's render arms (delivered as this
/// computer's own, as a poll's is) still can't end a shell, from a
/// customized terminal pane or any timer of the built-in's but its reaper.
/// Another plugin's own processes it may still stop.
#[test]
fn a_remote_renders_timer_never_ends_a_shell() {
    use crate::plugins::registry::{
        as_remote, rendering_for_phone,
        tests::{HANDLER, render_effects},
    };
    use crate::plugins::runtime::Effect;
    let running = shell("term-render-1");
    let timer = std::rc::Rc::new(RefCell::new((1, String::new())));
    let app = timed_app("term-render-1", timer);
    let render = |plugin: &str, builtin: bool, serial: u64, token: &str| {
        app.update(|cx| {
            fake(|_, _| Ok(String::new()));
            set_access(builtin, true);
            rendering_for_phone(|| {
                as_remote(Some(remote()), || {
                    render_effects(plugin, vec![Effect::SetTimer(serial, 1, token.into())], cx);
                });
            });
        });
        fire_timers(&app);
    };
    render(TERMINAL_PLUGIN, false, 1, "focus:3");
    assert!(running(), "a customized pane's render-armed timer");
    render(TERMINAL_PLUGIN, false, 1, "reap:3");
    assert!(running(), "a customized pane's reaper round");
    render(TERMINAL_PLUGIN, true, 1, "focus:3");
    assert!(running(), "the built-in's, but not its reaper");
    // Another plugin's own process: its Stop still works.
    let opts = crate::plugins::runtime::t::SpawnOptions {
        command: vec!["sleep".into(), "30".into()],
        cwd: std::env::temp_dir().display().to_string(),
        env: Vec::new(),
        pty: None,
    };
    crate::processes::global().spawn("user.server", "term-render-1", opts).unwrap();
    render("user.server", true, 1, "stop");
    crate::processes::eventually("another plugin's stop", || {
        !crate::processes::global().list("user.server").iter().any(|p| p.running)
    });
    HANDLER.with_borrow_mut(|h| *h = None);
    crate::processes::global().forget(TERMINAL_PLUGIN, "term-render-1");
    crate::processes::global().forget("user.server", "term-render-1");
}

/// Astra round 5, MUST 1: a callback a remote view's render set off but
/// that's delivered as this computer's own (its poll's timer) can't end a
/// shell through the task manager's `end-process`, can't pass a layout
/// command or call on, and can't close anything on this computer's layout.
/// Nothing's left marked after it: a local, non-reaper timer of the
/// built-in's that follows ends its shell as before (code review nit a).
#[test]
fn a_tainted_but_locally_delivered_callback_reaches_no_shell_and_no_layout() {
    use crate::plugins::{
        drive::probe,
        provenance::{self, Provenance},
        registry::{
            as_remote, dispatch, rendering_for_phone,
            tests::{DISPATCHED, DISPATCHED_PROVENANCE, HANDLER, render_effects},
        },
        runtime::{Effect, HostState, t},
    };
    let running = shell("term-taint-1");
    let timer = std::rc::Rc::new(RefCell::new((1, "focus:9".to_owned())));
    let app = timed_app("term-taint-1", timer);
    let pid = crate::processes::global()
        .list_all()
        .iter()
        .find(|p| p.plugin == TERMINAL_PLUGIN && p.info.id == "term-taint-1")
        .map(|p| u32::try_from(p.pid).unwrap())
        .unwrap();
    let ended = std::rc::Rc::new(RefCell::new(None));
    let saw = ended.clone();
    HANDLER.with_borrow_mut(|h| {
        *h = Some(Box::new(move |_, event, cx| {
            let t::UiEvent::Timer(_) = event else { return Vec::new() };
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "hal.task-manager".into();
            *saw.borrow_mut() = Some(crate::processes::end(&mut host, pid, true));
            vec![
                Effect::RunCommand("hal.layouts/close-workspace".into()),
                Effect::CallPlugin("hal.layouts".into(), "show-instead".into(), Vec::new()),
                Effect::Close("thread:t-1".into()),
                Effect::SetLayout("user.other".into()),
                Effect::Open("thread:t-2".into(), t::Placement::Auto),
                Effect::OpenChoosing("thread:t-3".into()),
                Effect::OpenNavigate("thread:t-4".into()),
                Effect::OpenInTab("thread:t-5".into()),
            ]
        }));
    });
    app.update(|cx| {
        fake(|_, _| Ok(String::new()));
        rendering_for_phone(|| {
            as_remote(Some(remote()), || {
                render_effects("user.monitor", vec![Effect::SetTimer(1, 1, "poll".into())], cx);
            });
        });
    });
    DISPATCHED.with_borrow_mut(Vec::clear);
    DISPATCHED_PROVENANCE.with_borrow_mut(Vec::clear);
    probe::take();
    let after = crate::log::last_seq();
    fire_timers(&app);
    // Delivered as this computer's own, but still the render's.
    assert_eq!(DISPATCHED.with_borrow(Clone::clone), [None]);
    assert_eq!(DISPATCHED_PROVENANCE.with_borrow(Clone::clone), [Provenance::Remote]);
    assert_eq!(*ended.borrow(), Some(Err(crate::processes::REMOTE_END.to_owned())));
    assert!(running(), "end-process refused");
    let seen = probe::take();
    assert!(!seen.iter().any(|(w, _)| *w == "run-command" || *w == "call-plugin"), "{seen:?}");
    // Astra round 6, MUST 4: nothing that changes this computer's layout
    // goes, at the one boundary they all pass.
    let logged = crate::log::lines(None, after, 200);
    let refused = logged
        .iter()
        .filter(|l| l.text.contains("isn't for this computer's layout"))
        .map(|l| l.text.clone())
        .collect::<Vec<_>>();
    for what in ["Close", "SetLayout", "Open(", "OpenChoosing", "OpenNavigate", "OpenInTab"] {
        assert!(refused.iter().any(|l| l.contains(what)), "{what} refused: {refused:?}");
    }
    app.read(|cx| assert_eq!(cx.global::<UiConfig>().layout, None, "the layout stays"));
    // This computer's own opens pass the boundary as before.
    let after = crate::log::last_seq();
    app.update(|cx| {
        provenance::local(|| {
            crate::plugins::registry::apply_effects(
                "user.monitor",
                vec![Effect::OpenInTab("thread:t-6".into())],
                cx,
            );
        });
    });
    let logged = crate::log::lines(None, after, 200);
    assert!(!logged.iter().any(|l| l.text.contains("isn't for this computer's layout")));
    // Nothing left behind.
    assert!(!provenance::is_set(), "no mark left after the tainted work");
    // This computer's own: a timer of the built-in's (not its reaper) set
    // by a local click ends the shell, as the terminal's own kill.
    HANDLER.with_borrow_mut(|h| *h = None);
    let timer = std::rc::Rc::new(RefCell::new((1, "focus:9".to_owned())));
    let app = timed_app("term-taint-1", timer);
    app.update(|cx| {
        fake(|_, _| Ok(String::new()));
        provenance::local(|| {
            dispatch(TERMINAL_PLUGIN, None, t::UiEvent::Action("later".into()), cx);
        });
    });
    fire_timers(&app);
    crate::processes::eventually("the local timer's kill", || !running());
    HANDLER.with_borrow_mut(|h| *h = None);
    crate::processes::global().forget(TERMINAL_PLUGIN, "term-taint-1");
}

/// Decision 1 (Astra round 5): a load of the terminal plugin has the host
/// resume its decided kills, as this computer's own, even while a remote
/// view's render is what's running when the load is noticed. A newer load
/// meanwhile resumes its own instead.
#[test]
fn the_host_resumes_kills_once_the_terminal_loads() {
    use crate::plugins::{
        provenance::{self, Provenance},
        registry::{as_remote, rendering_for_phone},
    };
    let app = app();
    app.update(|cx| {
        fake(|_, _| Ok(String::new()));
        rendering_for_phone(|| as_remote(Some(remote()), || terminal_loaded(TERMINAL_PLUGIN, cx)));
        terminal_loaded("user.other", cx);
    });
    app.run_until_parked();
    let (asked, ran) = FAKE.with_borrow_mut(|f| {
        let f = f.as_mut().unwrap();
        (std::mem::take(&mut f.calls), std::mem::take(&mut f.provenance))
    });
    assert_eq!(asked, [(RESUME_KILLS.to_owned(), Vec::<String>::new())]);
    assert_eq!(ran, [Provenance::Local]);
    assert!(!provenance::is_set());
    // A newer load before it runs: only the newer one's resume asks.
    let resumes = || {
        FAKE.with_borrow_mut(|f| std::mem::take(&mut f.as_mut().unwrap().calls))
            .into_iter()
            .filter(|(m, _)| m == RESUME_KILLS)
            .count()
    };
    app.update(|cx| {
        terminal_loaded(TERMINAL_PLUGIN, cx);
        // Loaded again before the deferred resume runs.
        FAKE.with_borrow_mut(|f| f.as_mut().unwrap().generation = 2);
    });
    app.run_until_parked();
    assert_eq!(resumes(), 0, "a newer load cancels it");
    app.update(|cx| terminal_loaded(TERMINAL_PLUGIN, cx));
    app.run_until_parked();
    assert_eq!(resumes(), 1, "the newer load's own");
    // A customized terminal plugin's resume isn't raised to Local.
    set_access(false, true);
    app.update(|cx| terminal_loaded(TERMINAL_PLUGIN, cx));
    app.run_until_parked();
    let ran = FAKE.with_borrow_mut(|f| std::mem::take(&mut f.as_mut().unwrap().provenance));
    assert_eq!(ran.last(), Some(&Provenance::Unknown));
}

/// Round 4: the reaper exception belongs to the instance that set the
/// timer, not to whichever runs when it's applied. A user copy's reaper
/// round, still queued when the built-in serves again, stays remote.
#[test]
fn a_copys_reaper_round_isnt_the_builtins() {
    use crate::plugins::{
        registry::{as_remote, dispatch, tests::HANDLER},
        runtime::t,
    };
    let running = shell("term-copy-1");
    // The copy (instance 5) sets it; the built-in (instance 1) runs by the
    // time it's applied and fires.
    let timer = std::rc::Rc::new(RefCell::new((5, "reap:1".to_owned())));
    let app = timed_app("term-copy-1", timer.clone());
    app.update(|cx| {
        fake(|_, _| Ok(String::new()));
        as_remote(Some(remote()), || {
            dispatch(TERMINAL_PLUGIN, None, t::UiEvent::Action("later".into()), cx);
        });
    });
    fire_timers(&app);
    assert!(running(), "the copy's round isn't the built-in's");
    // The built-in's own round, from its own serial: its reaper.
    timer.borrow_mut().0 = 1;
    app.update(|cx| {
        as_remote(Some(remote()), || {
            dispatch(TERMINAL_PLUGIN, None, t::UiEvent::Action("later".into()), cx);
        });
    });
    fire_timers(&app);
    crate::processes::eventually("the reaper's kill", || !running());
    HANDLER.with_borrow_mut(|h| *h = None);
    crate::processes::global().forget(TERMINAL_PLUGIN, "term-copy-1");
}

/// Round 3: an attach whose hold the plugin couldn't give at all (a
/// failed call, an answer that isn't a generation) is undone too; only an
/// explicit "no room" attaches without one.
#[test]
fn an_attach_whose_hold_failed_is_undone() {
    let process = "term-hold-failed";
    let opts = crate::plugins::runtime::t::SpawnOptions {
        command: vec!["sleep".into(), "30".into()],
        cwd: std::env::temp_dir().display().to_string(),
        env: Vec::new(),
        pty: Some((10, 40)),
    };
    crate::processes::global().spawn(TERMINAL_PLUGIN, process, opts).unwrap();
    let app = app();
    app.update(|cx| {
        let _ = connect(1, &proto::Feature::ALL, cx);
        views::test_terminal_pane(1, 1, process, false, cx);
        let attached =
            |cx: &App| crate::remote::terminals::handles(cx).iter().filter(|h| h.1 == 1).count();
        fake(|method, _| if method == HOLD { Err("trapped".into()) } else { Ok(String::new()) });
        assert_eq!(attach(1, 1, process, cx), Err(HOLD_UNSAVED.into()));
        assert_eq!(attached(cx), 0, "undone after a failed call");
        fake(|method, _| Ok(if method == HOLD { "7x".into() } else { String::new() }));
        assert_eq!(attach(1, 1, process, cx), Err(HOLD_UNSAVED.into()));
        assert_eq!(attached(cx), 0, "undone after an answer not understood");
    });
    crate::processes::global().forget(TERMINAL_PLUGIN, process);
}

/// S2: a view remembers its pin only once the terminal plugin has it
/// saved. With no such terminal yet, or a refused save, it asks again at
/// its next render, so a reference that becomes a real terminal is pinned.
#[test]
fn a_view_pins_again_until_the_pin_is_saved() {
    let app = app();
    app.update(|cx| {
        let answers = std::rc::Rc::new(RefCell::new(vec!["missing", "unsaved", "pinned"]));
        let next = answers.clone();
        fake(move |method, _| {
            Ok(if method == PIN { next.borrow_mut().remove(0) } else { "" }.to_owned())
        });
        let _ = connect(2, &proto::Feature::ALL, cx);
        views::test_terminal_pane(2, 1, "term-1", false, cx);
        // No such terminal yet: drawn (nothing to protect), asked again.
        assert_eq!(views::test_pin_shown(2, 1, cx), Ok(()));
        // Not saved: not drawn, asked again.
        assert!(views::test_pin_shown(2, 1, cx).is_err());
        // Saved: drawn, and never asked again by this instance.
        assert_eq!(views::test_pin_shown(2, 1, cx), Ok(()));
        assert_eq!(views::test_pin_shown(2, 1, cx), Ok(()));
        let pins = calls().into_iter().filter(|(m, _)| m == PIN).count();
        assert_eq!(pins, 3, "until pinned, then never again");
        assert!(answers.borrow().is_empty());
    });
}

#[test]
fn the_plugin_hears_the_paired_devices_once_per_load_and_after_unpairing() {
    let app = app();
    app.update(|cx| {
        fake(|_, _| Ok(String::new()));
        let device = connect(1, &proto::Feature::ALL, cx);
        let devices = || {
            FAKE.with_borrow_mut(|f| std::mem::take(&mut f.as_mut().unwrap().calls))
                .into_iter()
                .filter(|(m, _)| m == DEVICES)
                .collect::<Vec<_>>()
        };
        pin(1, "term-1", cx);
        pin(1, "term-2", cx);
        let told = devices();
        assert_eq!(told.len(), 1, "once");
        assert!(told[0].1.contains(&device));
        devices_changed(cx);
        assert_eq!(devices().len(), 1, "again after an unpairing");
    });
}

#[test]
fn this_computers_closes_settle_watched_then_decide() {
    let app = app();
    app.update(|cx| {
        fake(|_, _| Ok("closed".into()));
        answer(Some(Membership::No));
        local_closed("term-1", 1, cx);
        local_closed("term-2", 1, cx);
        assert_eq!(local_batch(cx), ["term-1", "term-2"]);
        // The layout has term-2 again (Undo): cancelled for good.
        let asked = local_batch(cx);
        local_answers(&asked, &[Membership::No, Membership::Yes], cx);
        assert_eq!(local_batch(cx), ["term-1"]);
        // An answer of the wrong length cancels all.
        local_closed("term-3", 1, cx);
        local_answers(&["term-1".into(), "term-3".into()], &[Membership::No], cx);
        assert!(local_batch(cx).is_empty());
        // Settled: a cancelled one is told so, without asking the layout.
        let ids: Vec<u64> = closing(cx).local.iter().map(|l| l.id).collect();
        ASKED.with_borrow_mut(Vec::clear);
        settle_local(ids[0], cx);
        assert!(ASKED.with_borrow(Vec::is_empty));
        let told = calls().pop().unwrap();
        assert_eq!(
            told,
            (LOCAL_CLOSED.to_owned(), ["term-1", "cancel", "0"].map(str::to_owned).to_vec())
        );
        // One that stayed out of the layout: asked again at the end.
        local_closed("term-4", 1, cx);
        let id = closing(cx).local.last().unwrap().id;
        views::test_terminal_pane(1, 1, "term-4", false, cx);
        settle_local(id, cx);
        assert_eq!(ASKED.with_borrow(Clone::clone), [(String::new(), "term-4".to_owned())]);
        let told = calls().pop().unwrap();
        assert_eq!(
            told.1,
            ["term-4", "no", "1"].map(str::to_owned),
            "a phone or computer still shows it"
        );
        assert!(closing(cx).local.iter().all(|l| l.id != id), "settled once");
    });
}

/// M4: a close settles only under the layout instance that authorized
/// it. A reload (or switch) of the layout meanwhile cancels it for good,
/// whatever the new instance answers, at the watch and at the settle.
#[test]
fn a_layout_reload_while_settling_cancels_for_good() {
    use crate::remote::membership::tests::SERIAL;
    let app = app();
    app.update(|cx| {
        fake(|_, _| Ok("parked".into()));
        answer(Some(Membership::No));
        local_closed("term-1", 1, cx);
        local_closed("term-2", 1, cx);
        // Reloaded: a fresh instance that doesn't have them either.
        SERIAL.set(Some(2));
        watch_local(cx);
        assert!(local_batch(cx).is_empty(), "cancelled at the watch");
        let id = closing(cx).local[0].id;
        settle_local(id, cx);
        assert_eq!(calls().pop().unwrap().1, ["term-1", "cancel", "0"].map(str::to_owned));
        // A settle with no watch in between: cancelled at the settle.
        local_closed("term-3", 2, cx);
        SERIAL.set(None);
        let id = closing(cx).local.last().unwrap().id;
        ASKED.with_borrow_mut(Vec::clear);
        settle_local(id, cx);
        assert!(ASKED.with_borrow(Vec::is_empty), "not asked: cancelled");
        assert_eq!(calls().pop().unwrap().1, ["term-3", "cancel", "0"].map(str::to_owned));
        // The same instance throughout: decided by its answer.
        SERIAL.set(Some(3));
        local_closed("term-4", 3, cx);
        let id = closing(cx).local.last().unwrap().id;
        settle_local(id, cx);
        assert_eq!(calls().pop().unwrap().1, ["term-4", "no", "0"].map(str::to_owned));
    });
}

/// Re-review M4: switching the layout away and back to the same
/// instance while a close settles, with no call into the layout between,
/// still cancels it for good.
#[test]
fn switching_the_layout_away_and_back_cancels_for_good() {
    let app = app();
    app.update(|cx| {
        fake(|_, _| Ok("parked".into()));
        answer(Some(Membership::No));
        local_closed("term-1", 1, cx);
        let before = cx.global::<UiConfig>().layout.clone();
        crate::plugins::config::update(cx, |c| c.layout = Some("user.other/grid".into()));
        crate::plugins::config::update(cx, |c| c.layout.clone_from(&before));
        assert!(local_batch(cx).is_empty(), "cancelled at the switch");
        let id = closing(cx).local[0].id;
        settle_local(id, cx);
        assert_eq!(calls().pop().unwrap().1, ["term-1", "cancel", "0"].map(str::to_owned));
        // Other settings changing, an unrelated plugin disabled among them:
        // the same layout runs, nothing cancelled.
        local_closed("term-2", 1, cx);
        crate::plugins::config::update(cx, |c| {
            c.live_reload.insert("x".into());
        });
        crate::plugins::config::update(cx, |c| {
            c.disabled.insert("user.unrelated".into());
        });
        assert_eq!(local_batch(cx), ["term-2"]);
    });
}

#[test]
fn watching_asks_once_for_everything_settling() {
    let app = app();
    app.update(|cx| {
        fake(|_, _| Ok(String::new()));
        answer(Some(Membership::No));
        watch_local(cx);
        assert!(ASKED.with_borrow(Vec::is_empty), "nothing settling: no query");
        local_closed("term-1", 1, cx);
        local_closed("term-2", 1, cx);
        watch_local(cx);
        assert_eq!(ASKED.with_borrow(Vec::len), 2);
        assert_eq!(local_batch(cx).len(), 2, "both still out of the layout");
        answer(Some(Membership::Unsure));
        watch_local(cx);
        assert!(local_batch(cx).is_empty(), "unsure cancels");
    });
}

#[test]
fn answers_are_read_strictly() {
    assert!(closed("gone").is_none());
    assert_eq!(
        closed("retained held"),
        Some(proto::Response::TerminalClosed {
            outcome: CloseOutcome::Retained,
            why: Some(RetainedWhy::Held)
        })
    );
    assert!(parse_found("hold x\n{}").is_none());
    assert!(parse_found("hold 3").is_none(), "no context");
    assert!(matches!(parse_found("hold 3\n{}"), Some(Found::Hold(3, _))));
}
