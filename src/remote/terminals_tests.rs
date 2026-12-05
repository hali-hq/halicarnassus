//! Attaching to a computer's terminals, with fake connections and desktop
//! views over real PTY processes (in the app's process registry, under a
//! plugin id of each test's own).

use std::{collections::HashMap, sync::mpsc::Receiver, time::Duration};

use super::*;
use crate::{
    plugins::{config::UiConfig, runtime::t},
    processes::eventually,
    remote::{
        Conn,
        server::{Out, Outbox, Via},
        test_resources::{TempProject, TestPairing},
        views,
    },
};

/// An app with the remote's globals and no connections.
fn app() -> gpui::TestAppContext {
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        cx.set_global(UiConfig::default());
        cx.set_global(registry::PluginRegistry::default());
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        cx.set_global(Remote::new(tx));
        views::init(cx);
    });
    app
}

/// Connection `conn` of a device paired as a computer (or a phone), its
/// grant as a hello asking for everything would leave it. Its outbox.
fn connect(conn: u64, computer: bool, cx: &mut App) -> (Receiver<Out>, String) {
    let kind = if computer {
        crate::remote::devices::Kind::Computer
    } else {
        crate::remote::devices::Kind::Phone
    };
    let device = {
        let mut devices = super::super::SHARED.devices.peek();
        devices.get_or_insert_with(Default::default).add("Device", 1, kind).id
    };
    let mut features = proto::Feature::ALL.to_vec();
    if !computer {
        features.retain(|f| *f != proto::Feature::DesktopViews);
    }
    proto::Feature::prune(&mut features);
    let (outbox, rx, _) = Outbox::detached();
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
    (rx, device)
}

/// A PTY process `id` of `plugin` that stays up a while.
fn pty(plugin: &str, id: &str) {
    let opts = t::SpawnOptions {
        command: vec!["sleep".into(), "30".into()],
        cwd: std::env::temp_dir().display().to_string(),
        env: Vec::new(),
        pty: Some((10, 40)),
    };
    processes::global().spawn(plugin, id, opts).unwrap();
}

fn piped(plugin: &str, id: &str) {
    let opts = t::SpawnOptions {
        command: vec!["sleep".into(), "30".into()],
        cwd: std::env::temp_dir().display().to_string(),
        env: Vec::new(),
        pty: None,
    };
    processes::global().spawn(plugin, id, opts).unwrap();
}

fn gone_events(rx: &Receiver<Out>) -> Vec<(u64, String)> {
    rx.try_iter()
        .filter_map(|out| match out {
            Out::Message(json, _) => serde_json::from_str::<serde_json::Value>(&json).ok(),
            _ => None,
        })
        .filter(|m| m["event"] == "terminal_gone")
        .map(|m| (m["handle"].as_u64().unwrap(), m["reason"].as_str().unwrap().to_owned()))
        .collect()
}

#[test]
fn attaching_is_refused_unless_a_computer_shows_a_terminal_in_its_current_tree() {
    let app = app();
    app.update(|cx| {
        let plugin = "t-refusals";
        for id in ["a", "b", "c", "d", "e", "f", "g", "h", "i"] {
            pty(plugin, id);
        }
        piped(plugin, "piped");
        // A phone: never granted, whatever it asked.
        let (_phone, _) = connect(1, false, cx);
        views::test_terminal_view(1, 1, plugin, &["a"], &[], cx);
        assert_eq!(attach(1, 1, "a", cx), Err(NOT_GRANTED.to_owned()));
        // A computer.
        let (_rx, _) = connect(2, true, cx);
        views::test_terminal_view(
            2,
            1,
            plugin,
            &["a", "b", "c", "d", "e", "f", "g", "h", "i", "piped"],
            &["old"],
            cx,
        );
        // Shown only by the tree before (or only in a list row: not in the
        // tree at all).
        assert!(attach(2, 1, "old", cx).is_err());
        assert!(attach(2, 1, "not-shown", cx).is_err());
        // Not on a PTY.
        assert_eq!(attach(2, 1, "piped", cx), Err("That isn't a terminal.".to_owned()));
        // A phone-form view of the computer's.
        views::test_mount(2, 2, false, cx);
        assert!(attach(2, 2, "a", cx).is_err());
        // Eight at most.
        let mut handles = Vec::new();
        for id in ["a", "b", "c", "d", "e", "f", "g", "h"] {
            handles.push(attach(2, 1, id, cx).unwrap());
        }
        assert!(attach(2, 1, "i", cx).unwrap_err().contains("At most 8"));
        // Handles are never reused, and another connection can't use one.
        let mut sorted = handles.clone();
        sorted.dedup();
        assert_eq!(sorted.len(), 8);
        assert_eq!(ack(1, handles[0], 1, cx), Err(errors::GONE.to_owned()));
        assert_eq!(detach(1, handles[0], cx), Err(errors::GONE.to_owned()));
        detach(2, handles[0], cx).unwrap();
        assert!(attach(2, 1, "i", cx).is_ok());
        processes::global().kill_plugin(plugin);
    });
}

#[test]
fn handles_end_with_their_view_tree_process_and_device() {
    let app = app();
    app.update(|cx| {
        let plugin = "t-invalid";
        for id in ["a", "b", "c", "d"] {
            pty(plugin, id);
        }
        let (rx, device) = connect(2, true, cx);
        views::test_terminal_view(2, 1, plugin, &["a", "b", "c"], &[], cx);
        views::test_terminal_view(2, 2, plugin, &["d"], &[], cx);
        let a = attach(2, 1, "a", cx).unwrap();
        let b = attach(2, 1, "b", cx).unwrap();
        let c = attach(2, 1, "c", cx).unwrap();
        let d = attach(2, 2, "d", cx).unwrap();
        // The tree stops showing a.
        views::test_show_terminals(2, 1, &["b", "c"], cx);
        sweep(cx);
        assert_eq!(gone_events(&rx), [(a, "not_shown".to_owned())]);
        // b is forgotten.
        processes::global().forget(plugin, "b");
        assert_eq!(ack(2, b, 1, cx), Err(errors::GONE.to_owned()));
        assert_eq!(gone_events(&rx), [(b, "forgotten".to_owned())]);
        // View 2 is unmounted.
        views::unmount(2, 2, cx);
        assert_eq!(gone_events(&rx), [(d, "unmounted".to_owned())]);
        assert!(handles(cx).iter().all(|(h, ..)| *h != d));
        // The device is unpaired.
        super::super::SHARED.devices.peek().as_mut().unwrap().revoke(&device);
        sweep(cx);
        assert_eq!(gone_events(&rx), [(c, "revoked".to_owned())]);
        assert!(handles(cx).is_empty());
        processes::global().kill_plugin(plugin);
    });
}

#[test]
fn a_closed_connection_takes_its_handles_and_its_size_claims() {
    let app = app();
    app.update(|cx| {
        let plugin = "t-closed";
        pty(plugin, "a");
        let (_rx, _) = connect(2, true, cx);
        views::test_terminal_view(2, 1, plugin, &["a"], &[], cx);
        let handle = attach(2, 1, "a", cx).unwrap();
        let pref = processes::size::Pref {
            size: processes::term_core::Size { rows: 30, cols: 100 },
            cell_px: (8, 16),
            seq: 1,
        };
        processes::global().size_prefer(plugin, "a", Side::Handle(handle), pref);
        processes::global().size_claim(plugin, "a", Side::Handle(handle));
        assert_eq!(
            processes::global().term(plugin, "a").unwrap().owner().0,
            Some(Side::Handle(handle))
        );
        closed(2, cx);
        assert!(handles(cx).is_empty());
        assert_eq!(processes::global().term(plugin, "a").unwrap().owner().0, None);
        processes::global().kill_plugin(plugin);
    });
}

#[test]
fn an_attached_computer_gets_frames_and_an_old_phone_on_the_same_host_none() {
    let app = app();
    let (computer_rx, phone_rx, source) = app.update(|cx| {
        let plugin = "t-frames";
        pty(plugin, "a");
        let (phone_rx, _) = connect(1, false, cx);
        views::test_terminal_view(1, 1, plugin, &["a"], &[], cx);
        let (computer_rx, _) = connect(2, true, cx);
        views::test_terminal_view(2, 1, plugin, &["a"], &[], cx);
        let handle = attach(2, 1, "a", cx).unwrap();
        let source = cx.global::<Remote>().conns[&2].out.terminals.clone();
        (computer_rx, phone_rx, (source, handle))
    });
    // The reader publishes a first screen; the writer would be woken.
    let (source, handle) = source;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let first = loop {
        if let super::super::term_stream::Pull::Part(json, true) =
            source.next_part(std::time::Instant::now())
        {
            break json;
        }
        assert!(std::time::Instant::now() < deadline, "no frame");
        std::thread::sleep(Duration::from_millis(10));
    };
    let message: serde_json::Value = serde_json::from_str(&first).unwrap();
    assert_eq!(message["event"], "terminal_frame");
    assert_eq!(message["handle"], handle);
    let frame: serde_json::Value = serde_json::from_str(message["part"].as_str().unwrap()).unwrap();
    assert_eq!(frame["handle"], handle);
    assert_eq!(
        (frame["meta"]["rows"].as_u64(), frame["meta"]["cols"].as_u64()),
        (Some(10), Some(40))
    );
    assert!(computer_rx.try_iter().any(|out| matches!(out, Out::Wake)));
    assert!(phone_rx.try_iter().all(|out| !matches!(out, Out::Wake)));
    processes::global().kill_plugin("t-frames");
}

// ---- Input --------------------------------------------------------------------------

/// A PTY process that records what it's sent, raw, in a file; `setup` is
/// printed first (modes the program asks for).
/// What a recorder's program wrote down; the file goes with it.
struct Recording(std::path::PathBuf);

impl std::ops::Deref for Recording {
    type Target = std::path::Path;
    fn deref(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).ok();
    }
}

/// What [`ready`] waits for on screen: the program's setup is done (raw
/// mode included: a canonical line discipline drops input past its line
/// limit rather than block).
const SET_UP: &str = "set-up-done";

fn recorder(plugin: &str, id: &str, setup: &str) -> Recording {
    let file = std::env::temp_dir().join(format!("hal-{plugin}-{id}-{}", std::process::id()));
    std::fs::remove_file(&file).ok();
    let script =
        format!("stty raw -echo; printf '{setup}{SET_UP}'; exec cat > '{}'", file.display());
    let opts = t::SpawnOptions {
        command: vec!["sh".into(), "-c".into(), script],
        cwd: std::env::temp_dir().display().to_string(),
        env: Vec::new(),
        pty: Some((10, 40)),
    };
    processes::global().spawn(plugin, id, opts).unwrap();
    Recording(file)
}

fn recorded(file: &std::path::Path, expect: &[u8]) {
    eventually("the input", || std::fs::read(file).unwrap_or_default().len() >= expect.len());
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(
        String::from_utf8_lossy(&std::fs::read(file).unwrap()),
        String::from_utf8_lossy(expect)
    );
}

/// Waits until the core has seen `mode` and published a screen.
/// The program set its modes and printed [`SET_UP`].
fn ready(plugin: &str, id: &str, mode: u64) {
    let term = processes::global().term(plugin, id).unwrap();
    eventually("the program's setup", || {
        term.modes() & mode == mode
            && term.latest().is_some_and(|s| s.lines.iter().any(|l| l.text.contains(SET_UP)))
    });
}

fn paste_all(conn: u64, handle: u64, paste: u64, text: &str, cx: &mut App) -> Result<(), String> {
    let parts: Vec<&[u8]> = text.as_bytes().chunks(wire::MAX_PASTE_PART).collect();
    for (i, part) in parts.iter().enumerate() {
        let text = String::from_utf8(part.to_vec()).unwrap();
        super::paste(
            conn,
            handle,
            paste,
            u32::try_from(i).unwrap(),
            i + 1 == parts.len(),
            &text,
            cx,
        )?;
    }
    Ok(())
}

#[test]
fn a_paste_is_encoded_with_the_hosts_modes_and_never_split() {
    let app = app();
    app.update(|cx| {
        let plugin = "t-paste";
        let bracketed = recorder(plugin, "on", "\\033[?2004h");
        let plain = recorder(plugin, "off", "");
        let (_rx, _) = connect(2, true, cx);
        views::test_terminal_view(2, 1, plugin, &["on", "off"], &[], cx);
        let on = attach(2, 1, "on", cx).unwrap();
        let off = attach(2, 1, "off", cx).unwrap();
        ready(plugin, "on", wire::mode::BRACKETED_PASTE);
        ready(plugin, "off", 0);
        // A, a frame behind, may think either: the host's mode decides.
        paste_all(2, on, 1, "a\nb", cx).unwrap();
        recorded(&bracketed, b"\x1b[200~a\nb\x1b[201~");
        // Another handle's text between two parts lands before the paste,
        // never inside it.
        let (_rx3, _) = connect(3, true, cx);
        views::test_terminal_view(3, 1, plugin, &["off"], &[], cx);
        let other = attach(3, 1, "off", cx).unwrap();
        super::paste(2, off, 2, 0, false, "AAA", cx).unwrap();
        text(3, other, "x", cx).unwrap();
        super::paste(2, off, 2, 1, true, "B\nB", cx).unwrap();
        recorded(&plain, b"xAAAB\rB");
        // Parts out of order, and too much, are refused.
        assert!(super::paste(2, off, 3, 1, true, "late", cx).is_err());
        let big = "y".repeat(wire::MAX_PASTE + 1);
        assert!(paste_all(2, off, 4, &big, cx).is_err());
        // Nothing to paste, or only escapes (dropped from a paste): no
        // bracket markers alone.
        assert_eq!(super::paste(2, on, 5, 0, true, "", cx), Err(super::EMPTY_PASTE.into()));
        assert_eq!(super::paste(2, on, 6, 0, true, "\x1b\x1b", cx), Err(super::EMPTY_PASTE.into()));
        processes::global().kill_plugin(plugin);
    });
}

#[test]
fn input_is_busy_once_a_stopped_program_has_half_a_megabyte_waiting() {
    let app = app();
    app.update(|cx| {
        let plugin = "t-busy";
        let opts = t::SpawnOptions {
            command: vec![
                "sh".into(),
                "-c".into(),
                format!("stty raw -echo; printf {SET_UP}; sleep 30"),
            ],
            cwd: std::env::temp_dir().display().to_string(),
            env: Vec::new(),
            pty: Some((10, 40)),
        };
        processes::global().spawn(plugin, "a", opts).unwrap();
        let (_rx, _) = connect(2, true, cx);
        views::test_terminal_view(2, 1, plugin, &["a"], &[], cx);
        let handle = attach(2, 1, "a", cx).unwrap();
        ready(plugin, "a", 0);
        let paste = "z".repeat(wire::MAX_PASTE);
        let mut results = Vec::new();
        for n in 0..4 {
            results.push(paste_all(2, handle, n, &paste, cx));
        }
        assert!(results[0].is_ok());
        assert_eq!(results.last().unwrap(), &Err(errors::BUSY.to_owned()));
        processes::global().kill_plugin(plugin);
    });
}

#[test]
fn mouse_reports_need_the_size_drawn_and_the_programs_ask() {
    let app = app();
    app.update(|cx| {
        let plugin = "t-mouse";
        let file = recorder(plugin, "m", "\\033[?1000h\\033[?1006h");
        recorder(plugin, "none", "");
        let (_rx, _) = connect(2, true, cx);
        views::test_terminal_view(2, 1, plugin, &["m", "none"], &[], cx);
        let handle = attach(2, 1, "m", cx).unwrap();
        let none = attach(2, 1, "none", cx).unwrap();
        ready(plugin, "m", wire::mode::MOUSE_CLICK | wire::mode::SGR_MOUSE);
        ready(plugin, "none", 0);
        let seq = processes::global().term(plugin, "m").unwrap().latest().unwrap().size_seq;
        let click = |seq, cx: &mut App| {
            let kind = wire::MouseKind::Down;
            let mods = wire::Modifiers::default();
            mouse(2, handle, seq, kind, wire::MouseButton::Left, (1, 2), mods, cx)
        };
        assert_eq!(click(seq + 1, cx), Err(errors::STALE.to_owned()), "drawn at another size");
        // A cell outside the terminal (10 x 40) is refused, not reported.
        let mods = wire::Modifiers::default();
        let outside = mouse(
            2,
            handle,
            seq,
            wire::MouseKind::Down,
            wire::MouseButton::Left,
            (10, 0),
            mods,
            cx,
        );
        assert_eq!(outside, Err(errors::STALE.to_owned()));
        let outside = mouse(
            2,
            handle,
            seq,
            wire::MouseKind::Down,
            wire::MouseButton::Left,
            (0, 40),
            mods,
            cx,
        );
        assert_eq!(outside, Err(errors::STALE.to_owned()));
        click(seq, cx).unwrap();
        recorded(&file, b"\x1b[<0;3;2M");
        let mods = wire::Modifiers::default();
        let off =
            mouse(2, none, 0, wire::MouseKind::Down, wire::MouseButton::Left, (0, 0), mods, cx);
        assert_eq!(off, Err(errors::STALE.to_owned()), "the program didn't ask");
        processes::global().kill_plugin(plugin);
    });
}

#[test]
fn keys_follow_the_application_cursor_mode() {
    let app = app();
    app.update(|cx| {
        let plugin = "t-keys";
        let file = recorder(plugin, "k", "\\033[?1h");
        let (_rx, _) = connect(2, true, cx);
        views::test_terminal_view(2, 1, plugin, &["k"], &[], cx);
        let handle = attach(2, 1, "k", cx).unwrap();
        ready(plugin, "k", wire::mode::APP_CURSOR);
        key(2, handle, "up", wire::Modifiers::default(), cx).unwrap();
        let ctrl = wire::Modifiers { control: true, ..Default::default() };
        key(2, handle, "c", ctrl, cx).unwrap();
        text(2, handle, "日本", cx).unwrap();
        recorded(&file, "\x1bOA\x03日本".as_bytes());
        assert!(text(2, handle, &"x".repeat(wire::MAX_TEXT + 1), cx).is_err());
        processes::global().kill_plugin(plugin);
    });
}

#[test]
fn a_programs_clipboard_write_reaches_only_the_side_active_when_it_wrote() {
    let app = app();
    app.update(|cx| {
        let plugin = "t-osc52";
        // Writes the clipboard each time it reads a line.
        let script = format!(
            "stty -echo; printf {SET_UP}; while read -r line; do printf '\\033]52;c;%s\\007' \"$(printf %s \"$line\" | base64)\"; done"
        );
        let opts = t::SpawnOptions {
            command: vec!["sh".into(), "-c".into(), script],
            cwd: std::env::temp_dir().display().to_string(),
            env: Vec::new(),
            pty: Some((10, 40)),
        };
        processes::global().spawn(plugin, "c", opts).unwrap();
        let key: processes::Key = (plugin.to_owned(), "c".to_owned());
        let (rx, _) = connect(2, true, cx);
        let (phone_rx, _) = connect(1, false, cx);
        views::test_terminal_view(2, 7, plugin, &["c"], &[], cx);
        let handle = attach(2, 7, "c", cx).unwrap();
        ready(plugin, "c", 0);
        let copied = |rx: &Receiver<Out>| -> Vec<(String, Option<u64>)> {
            rx.try_iter()
                .filter_map(|out| match out {
                    Out::Message(json, _) => serde_json::from_str::<serde_json::Value>(&json).ok(),
                    _ => None,
                })
                .filter(|m| m["event"] == "copy_text")
                .map(|m| (m["text"].as_str().unwrap().to_owned(), m["view"].as_u64()))
                .collect()
        };
        let written = |line: &str, cx: &mut App| {
            text(2, handle, &format!("{line}\r"), cx).unwrap();
            let mut write = None;
            eventually("the clipboard write", || {
                write = processes::global().take_clipboard(&key);
                write.is_some()
            });
            write.unwrap()
        };
        // Typing made this handle the active side: it gets it, for its view.
        let write = written("hello", cx);
        processes::deliver_clipboard(&key, write, cx);
        assert_eq!(copied(&rx), [("hello".to_owned(), Some(7))]);
        // Past the protocol's size, for a paired computer: dropped whole.
        let (owner, generation) = processes::global().term(plugin, "c").unwrap().owner();
        let big = crate::processes::term_link::ClipboardWrite {
            owner,
            generation,
            text: "x".repeat(wire::MAX_CLIPBOARD + 1),
        };
        processes::deliver_clipboard(&key, big, cx);
        assert!(copied(&rx).is_empty());
        // The owner changed between the write and its delivery: dropped.
        let write = written("second", cx);
        processes::claim_local(plugin, "c");
        processes::deliver_clipboard(&key, write, cx);
        assert!(copied(&rx).is_empty());
        // A handle that's gone by delivery: dropped, never sent elsewhere.
        let write = written("third", cx);
        detach(2, handle, cx).unwrap();
        processes::deliver_clipboard(&key, write, cx);
        assert!(copied(&rx).is_empty());
        // A phone never gets one.
        assert!(copied(&phone_rx).is_empty());
        processes::global().kill_plugin(plugin);
    });
}

// ---- Creating -----------------------------------------------------------------------

/// A live project and thread plus a project whose folder will disappear
/// after planning. Advertise them just as the host would on a connection.
fn live_catalog(project: &std::path::Path, gone: &std::path::Path, cx: &mut App) -> String {
    use crate::{app_state, remote::convert};
    use gpui::AppContext as _;

    let state = cx.new(|cx| app_state::AppState::new(None, Default::default(), cx));
    cx.set_global(app_state::AppStateHandle(state.clone()));
    state.update(cx, |s, cx| s.add_project(gone.to_path_buf(), cx));
    state.update(cx, |s, cx| s.add_project(project.to_path_buf(), cx));
    let id = state.read(cx).active_id(cx).unwrap();
    drop(state);
    let projects = convert::projects(cx, &mut convert::Images::default());
    let threads = convert::summaries(cx);
    let remote = cx.global_mut::<Remote>();
    remote.sent_projects = projects;
    remote.sent_threads = threads;
    id
}

#[test]
fn creating_needs_the_grant_and_a_project_this_connection_was_sent() {
    let app = app();
    let project = TempProject::new();
    let gone = TempProject::new();
    let plan = app.update(|cx| {
        let (_phone, phone) = connect(1, false, cx);
        let _phone_pairing = TestPairing(phone);
        let (_rx, device) = connect(2, true, cx);
        let device = TestPairing(device);
        let thread = live_catalog(&project.0, &gone.0, cx);
        // A phone: never.
        let phone = plan_create_now(1, "c0".into(), None, None, cx).err();
        assert_eq!(phone.as_deref(), Some(NOT_GRANTED));
        // A computer whose hello didn't ask for create.
        cx.global_mut::<Remote>().conns.get_mut(&2).unwrap().granted.create = false;
        assert!(plan_create_now(2, "c0".into(), None, None, cx).is_err());
        cx.global_mut::<Remote>().conns.get_mut(&2).unwrap().granted.create = true;
        // Not sent: refused.
        let other = plan_create_now(2, "c1".into(), Some("/elsewhere"), None, cx).err();
        assert_eq!(other.as_deref(), Some(errors::NO_SUCH_PROJECT));
        // A thread opens in its project; the device is the connection's.
        let plan = plan_create_now(2, "c2".into(), None, Some(&thread), cx).unwrap();
        assert_eq!(plan.project.as_deref(), project.0.to_str());
        assert_eq!(plan.device, device.0);
        assert_eq!(plan.folder(), Ok(project.0.display().to_string()));
        // A thread with another project than it says: refused.
        let wrong = plan_create_now(2, "c3".into(), gone.0.to_str(), Some(&thread), cx);
        assert!(wrong.is_err());
        // No project: home.
        let home = plan_create_now(2, "c5".into(), None, None, cx).unwrap();
        assert_eq!(home.folder(), Ok(std::env::var("HOME").unwrap()));
        plan_create_now(2, "c4".into(), gone.0.to_str(), None, cx).unwrap()
    });
    // A project whose folder is gone: refused, never home instead.
    drop(gone);
    assert_eq!(plan.folder(), Err(errors::NO_SUCH_PROJECT.to_owned()));
}

#[cfg(unix)]
#[test]
fn a_lossy_advertised_path_does_not_authorize_a_terminal() {
    use crate::{app_state, remote::convert};
    use gpui::AppContext as _;
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};

    let app = app();
    let project = TempProject::new();
    let non_utf8 = project.0.join(OsStr::from_bytes(b"example-\xff"));
    let advertised = non_utf8.to_string_lossy().into_owned();
    app.update(|cx| {
        let state =
            cx.new(|cx| app_state::AppState::new(Some(project.0.clone()), Default::default(), cx));
        cx.set_global(app_state::AppStateHandle(state));
        app_state::get(cx).update(cx, |s, _| s.projects[0].path = non_utf8);
        let projects = convert::projects(cx, &mut convert::Images::default());
        assert_eq!(projects[0].path, advertised);
        cx.global_mut::<Remote>().sent_projects = projects;

        let refusal = create_project(Some(&advertised), None, cx).unwrap_err();
        assert_eq!(refusal, errors::NO_SUCH_PROJECT);
        app_state::get(cx)
            .update(cx, |s, _| s.projects[0].path = std::path::PathBuf::from(&advertised));
        assert_eq!(create_project(Some(&advertised), None, cx), Ok(Some(advertised.as_str())));
    });
}

#[test]
fn a_device_opens_at_most_ten_a_minute_retries_aside() {
    let app = app();
    app.update(|cx| {
        let (_rx, _) = connect(2, true, cx);
        for n in 0..CREATES_PER_MINUTE {
            plan_create_now(2, format!("c{n}"), None, None, cx).unwrap();
        }
        // A retry of one of them still goes.
        assert!(plan_create_now(2, "c3".into(), None, None, cx).is_ok());
        let eleventh = plan_create_now(2, "c10".into(), None, None, cx).err();
        assert_eq!(eleventh.as_deref(), Some(errors::RATE));
        // Another device has its own.
        let (_rx3, _) = connect(3, true, cx);
        assert!(plan_create_now(3, "c10".into(), None, None, cx).is_ok());
        // A device with nothing in the last minute is forgotten.
        let creates = &mut terminals(cx).creates;
        for recent in creates.values_mut() {
            for (at, _) in recent.iter_mut() {
                *at -= Duration::from_secs(61);
            }
        }
        let (_rx4, _) = connect(4, true, cx);
        plan_create_now(4, "d0".into(), None, None, cx).unwrap();
        assert_eq!(terminals(cx).creates.len(), 1, "only the device just heard from");
    });
}

#[test]
fn hal_call_cant_create_a_terminal_for_a_computer() {
    let app = app();
    app.update(|cx| {
        let caller = t::Caller { plugin: None, thread: None, cwd: String::new() };
        let args = ["dev".into(), "c1".into(), "/".into(), String::new()];
        let refused = registry::call_method("hal.terminal", "computer-create", &args, &caller, cx);
        assert!(refused.unwrap_err().contains("the host's own"));
    });
}

fn plan_create_now(
    conn: u64,
    create: String,
    project: Option<&str>,
    thread: Option<&str>,
    cx: &mut App,
) -> Result<CreatePlan, String> {
    plan_create(conn, create, project, thread, Some(crate::handoff::boot_id()), cx)
}

#[test]
fn a_create_made_before_a_cold_start_starts_nothing() {
    let app = app();
    app.update(|cx| {
        // The grant is checked first: a phone is told it isn't allowed,
        // whatever run it names.
        let (_phone, _) = connect(1, false, cx);
        let phone = plan_create(1, "c0".into(), None, None, Some("an-earlier-run"), cx).err();
        assert_eq!(phone.as_deref(), Some(NOT_GRANTED));
        let (_rx, _) = connect(2, true, cx);
        let old = plan_create(2, "c1".into(), None, None, Some("an-earlier-run"), cx).err();
        assert_eq!(old.as_deref(), Some(errors::RESTARTED));
        let unsaid = plan_create(2, "c1".into(), None, None, None, cx).err();
        assert_eq!(unsaid.as_deref(), Some(errors::RESTARTED));
        assert!(plan_create_now(2, "c1".into(), None, None, cx).is_ok());
    });
}

/// A terminal that exited while nobody followed it: attaching gets its
/// last screen, saying it ended.
#[test]
fn attaching_to_an_exited_terminal_gets_its_last_frame() {
    let app = app();
    let (source, handle) = app.update(|cx| {
        let plugin = "t-exited";
        let opts = t::SpawnOptions {
            command: vec!["sh".into(), "-c".into(), "echo bye; exit 3".into()],
            cwd: std::env::temp_dir().display().to_string(),
            env: Vec::new(),
            pty: Some((10, 40)),
        };
        processes::global().spawn(plugin, "x", opts).unwrap();
        eventually("the exit", || {
            processes::global().info(plugin, "x").is_some_and(|info| !info.running)
        });
        let (_rx, _) = connect(2, true, cx);
        views::test_terminal_view(2, 1, plugin, &["x"], &[], cx);
        let handle = attach(2, 1, "x", cx).unwrap();
        (cx.global::<Remote>().conns[&2].out.terminals.clone(), handle)
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let first = loop {
        if let super::super::term_stream::Pull::Part(json, true) =
            source.next_part(std::time::Instant::now())
        {
            break json;
        }
        assert!(std::time::Instant::now() < deadline, "no frame");
        std::thread::sleep(Duration::from_millis(10));
    };
    let message: serde_json::Value = serde_json::from_str(&first).unwrap();
    assert_eq!(message["handle"], handle);
    let frame: serde_json::Value = serde_json::from_str(message["part"].as_str().unwrap()).unwrap();
    assert_eq!(frame["meta"]["exit"], serde_json::json!({"status": "exited", "code": 3}));
    assert!(
        frame["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["text"].as_str().unwrap().starts_with("bye"))
    );
    app.update(|_| processes::global().kill_plugin("t-exited"));
}
