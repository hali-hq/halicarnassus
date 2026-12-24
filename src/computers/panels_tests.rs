use std::{collections::HashSet, mem::drop};

use gpui::{AppContext as _, SharedString};
use hal_remote_client::{ExtOut, Extension};
use hal_remote_proto::{self as proto, Event, Request, view::NodeKind};

use super::*;
use crate::plugins::view::{Mount, PluginView};

const S: &str = "0123456789abcdef";

fn offer(plugin: &str, panel: &str) -> proto::PanelOffer {
    proto::PanelOffer {
        plugin: plugin.into(),
        panel: panel.into(),
        title: panel.into(),
        project: None,
        scope: proto::PanelScope::App,
        icon: None,
        extension_point: None,
        summary: None,
        order: None,
        threads: None,
    }
}

fn catalog(offers: Vec<proto::PanelOffer>) -> proto::Catalog {
    proto::Catalog { panels: offers, ..proto::Catalog::default() }
}

fn node(kind: NodeKind, children: Vec<u32>) -> proto::ViewNode {
    proto::ViewNode { children, ..proto::ViewNode::new(kind) }
}

#[test]
fn remote_references_carry_their_context_and_are_never_threads_or_folders() {
    let context = RemoteProps {
        project: Some("/srv/app".into()),
        thread: Some("t-1".into()),
        props: r#"{"tab":2}"#.into(),
    };
    let remote = RemoteRef::new(S, "panel:only.on.b/main", context);
    let qualified = remote.qualified();
    assert!(qualified.starts_with("remote:0123456789abcdef:panel:only.on.b/main#ctx="));
    let parsed = parse(&qualified).expect("a remote panel");
    assert_eq!(parsed, remote);
    assert_eq!(parsed.panel(), Some(("only.on.b", "main")));
    // Without a context it's the plain form.
    let bare = RemoteRef::new(S, "file:/srv/a.rs", RemoteProps::default());
    assert_eq!(bare.qualified(), "remote:0123456789abcdef:file:/srv/a.rs");
    assert_eq!(parse(&bare.qualified()), Some(bare));
    // A thread (no colon), a folder (a path), a local panel, a bad context.
    for not_one in [
        "remote:0123456789abcdef:3f2c-uuid",
        "remote:0123456789abcdef:/srv/a:b",
        "panel:hal.files/pane",
        "remote:0123456789abcdef:panel:x/y#ctx={not json",
        "remote:nope:panel:x/y",
    ] {
        assert!(parse(not_one).is_none(), "{not_one}");
    }
}

#[test]
fn a_remote_views_scope_is_never_a_plugin_id() {
    let key = scope_key(S, 7);
    assert_eq!(parse_scope(&key), Some((S, 7)));
    assert!(ids::is_remote(&key));
    assert!(parse(&key).is_none());
    assert!(parse_scope("hal.files").is_none());
}

/// A desktop extension, welcomed with `offers` in its computer catalog.
fn welcomed(desktop: &mut Desktop, offers: Vec<proto::PanelOffer>) -> Vec<(Request, Option<u64>)> {
    desktop.computer_catalog(Some(catalog(offers)));
    let mut out = ExtOut::default();
    desktop.welcome("1", Some(catalog(Vec::new())), &mut out);
    out.requests().to_vec()
}

#[test]
fn a_fresh_welcome_mounts_from_the_computer_catalog_parents_first() {
    let mut desktop = Desktop::default();
    let parent = desktop
        .mounts
        .mount_as(10, MountSpec { show: "panel:only.on.b/main".into(), ..MountSpec::default() });
    assert!(matches!(
        parent,
        Some(Request::MountView { form_factor: proto::FormFactor::Desktop, .. })
    ));
    let slot = Some(proto::SlotOf { parent: 10, id: "s".into() });
    desktop.mounts.mount_as(
        11,
        MountSpec { show: "panel:only.on.b/child".into(), slot, ..MountSpec::default() },
    );
    // A handle in use, or an older one, is refused.
    assert!(desktop.mounts.mount_as(11, MountSpec::default()).is_none());
    let sent = welcomed(&mut desktop, vec![offer("only.on.b", "main")]);
    let views: Vec<u64> = sent
        .iter()
        .filter_map(|(r, tag)| match r {
            Request::MountView { view, .. } => {
                assert_eq!(*tag, Some(*view), "mounts are tagged: an error ends the view");
                Some(*view)
            }
            _ => None,
        })
        .collect();
    assert_eq!(views, vec![10, 11]);
}

#[test]
fn identical_ids_on_both_computers_stay_the_other_computers() {
    let mut desktop = Desktop::default();
    desktop
        .mounts
        .mount_as(1, MountSpec { show: "panel:hal.terminal/pane".into(), ..MountSpec::default() });
    welcomed(&mut desktop, vec![offer("hal.terminal", "pane")]);
    // The same process name and file number a local plugin might have.
    let nodes = vec![
        node(NodeKind::TerminalText { process: "shell-1".into() }, vec![]),
        node(NodeKind::FileText { file: 1, line_numbers: true }, vec![]),
        node(NodeKind::Image(proto::ImageRef("shot.png".into())), vec![]),
        node(NodeKind::Vector("chart".into()), vec![]),
        node(NodeKind::Container, vec![0, 1, 2, 3]),
    ];
    let mut out = ExtOut::default();
    desktop.event(Event::View { view: 1, rev: 1, plugin: "hal.terminal".into(), nodes }, &mut out);
    let drained = desktop.take(S, Some(true), false, TermAccess::default());
    let tree = &drained.trees[0];
    assert_eq!(tree.plugin, "hal.terminal");
    // Drawn by the remote view's adapters, by that view's mount.
    assert!(
        matches!(&tree.nodes[0].kind, t::NodeKind::Terminal(spec) if spec.process == "shell-1")
    );
    assert!(matches!(&tree.nodes[1].kind, t::NodeKind::FileView(spec) if spec.file == 1));
    let t::NodeKind::Image(picture) = &tree.nodes[2].kind else { panic!() };
    assert!(picture.starts_with(&ids::qualify(S, "image/")), "{picture}");
    assert!(ids::refuse_path(picture).is_err());
}

#[test]
fn held_rows_stay_within_what_the_computer_keeps() {
    assert_eq!(row_slack(0), 64);
    assert_eq!(row_slack(MAX_ROWS_HELD - 10), 10);
    assert_eq!(row_slack(MAX_ROWS_HELD + 5), 0);
}

#[test]
fn every_row_drawn_counts_and_the_computer_hears_only_changes() {
    let mut drawn = RowsDrawn::default();
    // Rows 0..30 drawn from the cache, then one that isn't here yet.
    for row in 0..30 {
        drawn.note("l", row, false);
    }
    drawn.note("l", 30, true);
    assert_eq!(drawn.take(), vec![("l".to_owned(), 0, 30)], "the whole range, not the miss");
    // The same rows again, all cached: nothing to say.
    for row in 0..=30 {
        drawn.note("l", row, false);
    }
    assert!(drawn.take().is_empty());
    // Scrolled one row, all cached: the margin moves, so it hears.
    for row in 1..=31 {
        drawn.note("l", row, false);
    }
    assert_eq!(drawn.take(), vec![("l".to_owned(), 1, 31)]);
    // A missing row is asked for even in the same range.
    drawn.note("l", 1, false);
    drawn.note("l", 31, true);
    assert_eq!(drawn.take(), vec![("l".to_owned(), 1, 31)]);
}

/// A tree with a lazy list of `n` rows, `k0`…
fn list_tree(n: usize) -> Vec<proto::ViewNode> {
    vec![node(
        NodeKind::List {
            id: "l".into(),
            items: (0..n).map(|i| format!("k{i}")).collect(),
            follow_tail: false,
            rows: true,
        },
        vec![],
    )]
}

fn rows(range: std::ops::Range<usize>) -> Vec<proto::ListRow> {
    range
        .map(|i| proto::ListRow {
            key: format!("k{i}"),
            nodes: vec![node(NodeKind::Text { content: i.to_string(), selectable: false }, vec![])],
        })
        .collect()
}

#[test]
fn rows_on_screen_stay_held_as_the_list_scrolls() {
    let mut desktop = Desktop::default();
    desktop.mounts.mount_as(1, MountSpec { show: "panel:p/a".into(), ..MountSpec::default() });
    welcomed(&mut desktop, vec![offer("p", "a")]);
    let mut out = ExtOut::default();
    desktop.event(
        Event::View { view: 1, rev: 1, plugin: "p".into(), nodes: list_tree(300) },
        &mut out,
    );
    // Rows far above, then the 31 on screen, all held.
    desktop.event(Event::ListRows { view: 1, list: "l".into(), rows: rows(0..200) }, &mut out);
    desktop.take(S, Some(true), false, TermAccess::default());
    let on_screen: Vec<String> = (100..131).map(|i| format!("k{i}")).collect();
    let keep: HashSet<&str> = on_screen.iter().map(String::as_str).collect();
    desktop.mounts.release_rows(1, "l", &keep, row_slack(keep.len()));
    // Those on screen stay; the rest go, here and (by `released`) on the
    // main side.
    assert!(desktop.mounts.list_rows(1, "l", 100, 31).is_empty(), "all 31 still held");
    let drained = desktop.take(S, Some(true), false, TermAccess::default());
    let released: usize = drained.released.iter().map(|(_, _, keys)| keys.len()).sum();
    assert_eq!(released, 200 - 31);
    assert!(
        drained.released.iter().all(|(_, _, keys)| keys.iter().all(|k| !keep.contains(k.as_str())))
    );
}

#[test]
fn rows_whose_request_failed_are_asked_for_again() {
    let mut desktop = Desktop::default();
    desktop.mounts.mount_as(1, MountSpec { show: "panel:p/a".into(), ..MountSpec::default() });
    welcomed(&mut desktop, vec![offer("p", "a")]);
    let mut out = ExtOut::default();
    desktop
        .event(Event::View { view: 1, rev: 1, plugin: "p".into(), nodes: list_tree(3) }, &mut out);
    let asked = desktop.mounts.list_rows(1, "l", 0, 3);
    assert_eq!(asked.len(), 1);
    desktop
        .rows_asked
        .insert(ROWS_TAG, (1, "l".into(), vec!["k0".into(), "k1".into(), "k2".into()]));
    assert!(desktop.mounts.list_rows(1, "l", 0, 3).is_empty(), "asked, not here yet");
    desktop.reply(ROWS_TAG, proto::ReplyResult::Error("busy".into()), &mut out);
    assert_eq!(desktop.mounts.list_rows(1, "l", 0, 3).len(), 1, "asked again");
    // A mount's error still ends its view.
    desktop.reply(1, proto::ReplyResult::Error("gone".into()), &mut out);
    assert_eq!(desktop.take(S, Some(true), false, TermAccess::default()).gone.len(), 1);
}

#[test]
fn a_context_with_a_hash_reads_back() {
    let context = RemoteProps {
        project: Some("/srv/a#ctx=b".into()),
        thread: None,
        props: r##"{"q":"#ctx="}"##.into(),
    };
    let remote = RemoteRef::new(S, "panel:p/a", context);
    assert_eq!(parse(&remote.qualified()), Some(remote));
}

#[gpui::test]
fn a_remote_view_never_reaches_the_local_plugin_of_the_same_id(cx: &mut gpui::TestAppContext) {
    use crate::plugins::drive::probe;
    let app = crate::plugins::registry::tests::bare_app();
    let _ = cx;
    app.update(|cx| {
        // `hal.palette` is a plugin here too.
        let remote = RemoteRef::new(S, "panel:hal.palette/palette", RemoteProps::default());
        let view = cx
            .new(|cx| PluginView::new_remote(&remote, None, Mount::top("pane", String::new()), cx));
        let key = view.read(cx).plugin.clone();
        let mount = parse_scope(&key).map(|(_, m)| m).expect("a scope key");
        assert_eq!(scope_key(S, mount), key, "inputs and scrolls go by the mount");
        assert!(crate::plugins::registry::instance(&key, cx).is_none());
        let mut button = node(NodeKind::Container, vec![]);
        button.on = vec![proto::view::Handler {
            event: proto::view::EventKind::Click,
            action: "go".into(),
        }];
        let tree = Tree {
            view: mount,
            generation: 1,
            events: false,
            plugin: "hal.palette".into(),
            nodes: super::super::panel_nodes::tree(S, &[button], false),
            inputs: HashMap::new(),
            resets: Vec::new(),
        };
        apply(
            S,
            Drained { trees: vec![tree], access: Some(Access::Granted), ..Drained::default() },
            cx,
        );
        probe::take();
        view.update(cx, |view, cx| view.fire_action("go".into(), cx));
        crate::plugins::inputs::dispatch_for_test(&key, "q", cx);
        let seen = probe::take();
        assert!(!seen.iter().any(|(what, _)| *what == "dispatch"), "{seen:?}");
    });
}

#[test]
fn effects_of_views_no_longer_mounted_are_dropped() {
    let mut desktop = Desktop::default();
    desktop.mounts.mount_as(1, MountSpec { show: "panel:p/a".into(), ..MountSpec::default() });
    welcomed(&mut desktop, vec![offer("p", "a")]);
    let mut out = ExtOut::default();
    let toast = |view| Event::Toast {
        view,
        plugin: "p".into(),
        plugin_name: "P".into(),
        key: String::new(),
        level: proto::ToastLevel::Info,
        title: "Hi".into(),
        body: None,
    };
    desktop.event(Event::ViewFocus { view: 99, input: None }, &mut out);
    desktop.event(toast(Some(99)), &mut out);
    desktop.event(
        Event::CapabilityRefused {
            view: Some(99),
            plugin: "p".into(),
            capability: "threads".into(),
            reason: "no".into(),
        },
        &mut out,
    );
    desktop.event(Event::OpenThread { thread: "t".into(), view: Some(99) }, &mut out);
    desktop.event(Event::CopyText { text: "x".into(), view: Some(99) }, &mut out);
    desktop.event(
        Event::OpenUrl { url: "https://a.b".into(), browser: false, view: Some(99) },
        &mut out,
    );
    assert!(desktop.take(S, Some(true), false, TermAccess::default()).effects.is_empty());
    // From a mounted view, or one the host doesn't name, it lands.
    desktop.event(toast(Some(1)), &mut out);
    desktop.event(toast(None), &mut out);
    assert_eq!(desktop.take(S, Some(true), false, TermAccess::default()).effects.len(), 2);
}

#[test]
fn a_view_without_the_keyboard_here_cannot_take_it() {
    // B's Changes mounts again on reconnect and asks for the keyboard while
    // the user types in another pane here: refused.
    let mut desktop = Desktop::default();
    desktop
        .mounts
        .mount_as(1, MountSpec { show: "hal.changes.pane:new".into(), ..MountSpec::default() });
    welcomed(&mut desktop, Vec::new());
    let mut out = ExtOut::default();
    desktop.event(Event::ViewFocus { view: 1, input: None }, &mut out);
    desktop.event(Event::ViewFocus { view: 1, input: Some("filter".into()) }, &mut out);
    assert!(desktop.take(S, Some(true), false, TermAccess::default()).effects.is_empty());
    // Another of its views having the keyboard here doesn't count either.
    desktop.mounts.mount_as(2, MountSpec { show: "panel:p/a".into(), ..MountSpec::default() });
    desktop.focused = Some(2);
    desktop.event(Event::ViewFocus { view: 1, input: None }, &mut out);
    assert!(desktop.take(S, Some(true), false, TermAccess::default()).effects.is_empty());
    // Once the user is in it, it moves the keyboard within itself.
    desktop.focused = Some(1);
    desktop.event(Event::ViewFocus { view: 1, input: Some("filter".into()) }, &mut out);
    assert_eq!(desktop.take(S, Some(true), false, TermAccess::default()).effects.len(), 1);
}

/// A view of `server` held on the main side, with no view drawing it.
fn held(server: &str) -> Held {
    Held {
        server: server.to_owned(),
        owner: gpui::WeakEntity::new_invalid(),
        context: RemoteProps::default(),
        spec: MountSpec::default(),
        plugin: "p".into(),
        generation: 0,
        events: false,
        version: 0,
        nodes: None,
        rows: HashMap::new(),
        commands: Vec::new(),
        keys: Vec::new(),
        sliders: Vec::new(),
        list_drops: Vec::new(),
        pacing: Pacing::default(),
        sent_keybindings: BTreeMap::new(),
        gone: None,
        terminals: HashMap::new(),
        files: HashMap::new(),
        navs: HashMap::new(),
        shows: Vec::new(),
        reads: HashMap::new(),
    }
}

#[test]
fn a_row_let_go_and_asked_again_before_the_drain_stays() {
    let mut desktop = Desktop::default();
    desktop.mounts.mount_as(1, MountSpec { show: "panel:p/a".into(), ..MountSpec::default() });
    welcomed(&mut desktop, vec![offer("p", "a")]);
    let mut out = ExtOut::default();
    desktop.event(
        Event::View { view: 1, rev: 1, plugin: "p".into(), nodes: list_tree(300) },
        &mut out,
    );
    desktop.event(Event::ListRows { view: 1, list: "l".into(), rows: rows(0..200) }, &mut out);
    let mut panels = Panels::default();
    panels.held.insert(1, held(S));
    let first = desktop.take(S, Some(true), false, TermAccess::default());
    let mut touched = HashSet::new();
    panels.keep_rows(S, first.released, first.trees, first.rows, &mut touched);
    // Rows 100..130 on screen: the rest let go, and nothing drains yet.
    let on_screen: Vec<String> = (100..131).map(|i| format!("k{i}")).collect();
    let keep: HashSet<&str> = on_screen.iter().map(String::as_str).collect();
    desktop.mounts.release_rows(1, "l", &keep, row_slack(keep.len()));
    // Scrolled back up: 60..90 asked again and here, in the same drain as
    // their release.
    assert_eq!(desktop.mounts.list_rows(1, "l", 60, 30).len(), 1);
    desktop.event(Event::ListRows { view: 1, list: "l".into(), rows: rows(60..90) }, &mut out);
    let second = desktop.take(S, Some(true), false, TermAccess::default());
    assert!(second.released.iter().any(|(_, _, keys)| keys.contains(&"k60".to_owned())));
    panels.keep_rows(S, second.released, second.trees, second.rows, &mut touched);
    let list = &panels.held[&1].rows["l"];
    assert!((60..90).all(|i| list.contains_key(&format!("k{i}"))), "the rows on screen stay");
    assert!(!list.contains_key("k10"), "those let go went");
}

#[gpui::test]
fn a_server_only_plugin_draws_from_its_mount_and_forgetting_clears_it(
    cx: &mut gpui::TestAppContext,
) {
    let app = crate::plugins::registry::tests::bare_app();
    let _ = cx;
    app.update(|cx| {
        // `hal.palette` is installed here too: the view never uses it.
        for reference in ["panel:only.on.b/main", "panel:hal.palette/palette"] {
            let remote = RemoteRef::new(S, reference, RemoteProps::default());
            let view = cx.new(|cx| {
                PluginView::new_remote(&remote, None, Mount::top("pane", String::new()), cx)
            });
            let (plugin, mount) = {
                let v = view.read(cx);
                assert!(v.is_remote());
                let plugin: String = v.plugin.clone();
                let mount = parse_scope(&plugin).map(|(_, m)| m).expect("a scope key");
                (plugin, mount)
            };
            assert!(ids::is_remote(&plugin), "never a local plugin's id: {plugin}");
            // Offline: nothing to draw yet, and it may not act.
            assert!(!usable(S, cx));
            let nodes =
                vec![node(NodeKind::Text { content: "on B".into(), selectable: false }, vec![])];
            let tree = Tree {
                view: mount,
                generation: 1,
                events: false,
                plugin: remote.panel().unwrap().0.into(),
                nodes: super::super::panel_nodes::tree(S, &nodes, false),
                inputs: HashMap::new(),
                resets: Vec::new(),
            };
            apply(
                S,
                Drained { trees: vec![tree], access: Some(Access::Granted), ..Drained::default() },
                cx,
            );
            let shown = shown(mount, 0, cx).expect("held");
            assert_eq!(shown.nodes.as_ref().map(|n| n.len()), Some(1));
            assert_eq!(shown.plugin, remote.panel().unwrap().0);
            // Forgotten while offline: its tree goes, and it says why.
            forget(S, cx);
            let shown = super::shown(mount, 0, cx).expect("still mounted here");
            assert!(shown.nodes.is_none());
            assert_eq!(shown.gone.as_deref(), Some(FORGOTTEN));
            drop(view);
        }
    });
}

#[test]
fn a_lost_or_unsent_request_keeps_the_last_screen_and_draws_nothing() {
    let screen = |lines: &[&str]| Text {
        lines: lines.iter().map(|l| SharedString::from((*l).to_owned())).collect(),
        asking: true,
        ..Text::default()
    };
    let take = |text: &mut Text, response: Response| match response {
        Response::TerminalScreen { lines, .. } => {
            *text = Text { lines: shared(lines), ..Text::default() };
            true
        }
        _ => false,
    };
    for lost in [Fetched::NoLink, Fetched::Reply(Err(hal_remote_client::Error::Disconnected))] {
        let mut text = screen(&["$ make", "ok"]);
        assert!(!settle(&mut text, lost, take), "nothing to redraw, so no loop");
        assert_eq!(text.lines.len(), 2, "the last screen stays");
        assert!(text.stale && !text.asking && text.error.is_none());
    }
    let mut text = screen(&["old"]);
    let refused = Fetched::Reply(Err(hal_remote_client::Error::Host { reason: "no".into() }));
    assert!(settle(&mut text, refused, take));
    assert!(text.error.is_some());
    let mut text = screen(&["old"]);
    let fresh = Response::TerminalScreen { lines: vec!["new".into()], cols: 80, rows: 24 };
    assert!(settle(&mut text, Fetched::Reply(Ok(fresh)), take));
    assert_eq!(&*text.lines[0], "new");
}

#[test]
fn a_thread_on_another_computer_is_a_reference_of_its_too() {
    for r in [
        "remote:04b55bf110a55376:thing:x1",
        "remote:04b55bf110a55376:file:/private/tmp/a",
        // A plugin's own kind, qualified by its id.
        "remote:04b55bf110a55376:hal.changes.pane:new",
        "remote:04b55bf110a55376:hal.git-history:/srv/repo",
    ] {
        assert!(parse(r).is_some(), "{r}");
    }
    let r = format!("remote:{S}:thread:a2f02242-8f03-4b1c-82ac-56458713411f");
    assert_eq!(
        parse(&r).map(|r| r.reference),
        Some("thread:a2f02242-8f03-4b1c-82ac-56458713411f".to_owned())
    );
}

#[gpui::test]
fn bare_computer_place_lists_only_app_panels_and_keeps_last_list_offline(
    cx: &mut gpui::TestAppContext,
) {
    let app = crate::plugins::registry::tests::bare_app();
    let _ = cx;
    app.update(|cx| {
        let mut remotes = super::super::Remotes::default();
        remotes.mirror.set_servers(vec![super::super::mirror::ServerInfo {
            id: S.into(),
            name: "Linux box".into(),
            state: ServerState::Connected,
            initials: None,
            device_id: None,
        }]);
        cx.set_global(remotes);

        let mut app_usage = offer("hal.usage", "pane");
        app_usage.title = "Token usage".into();
        app_usage.icon = Some("columns".into());
        let mut app_schedules = offer("hal.schedules", "pane");
        app_schedules.title = "Schedules".into();
        app_schedules.icon = Some("refresh".into());
        let mut proj_files = offer("hal.files", "files");
        proj_files.title = "Files".into();
        proj_files.scope = proto::PanelScope::Project;
        let mut scoped_app = offer("site.tool", "board");
        scoped_app.project = Some("/srv/site".into());
        let mut ext_app = offer("hal.mini-agent", "days");
        ext_app.extension_point = Some("hal.sidebar/sections".into());
        // A thread's own drawer section (the run), and a folder panel there.
        let mut run = offer("hal.orchestrator", "run");
        run.extension_point = Some("hal.conversation/drawer".into());
        run.scope = proto::PanelScope::Thread;
        run.summary = Some("run-summary".into());
        let mut changes = offer("hal.changes", "drawer");
        changes.extension_point = Some("hal.conversation/drawer".into());
        changes.scope = proto::PanelScope::Project;

        apply(
            S,
            Drained {
                access: Some(Access::Granted),
                catalog: Some(Arc::new(catalog(vec![
                    app_schedules,
                    app_usage,
                    proj_files,
                    scoped_app,
                    ext_app,
                    run,
                    changes,
                ]))),
                ..Drained::default()
            },
            cx,
        );

        let bare = format!("remote:{S}");
        let listed = computer_panels(&bare, "", cx).expect("app panels");
        let refs: Vec<(&str, &str, &str)> =
            listed.iter().map(|p| (p.title.as_str(), p.panel.as_str(), p.icon.as_str())).collect();
        assert_eq!(
            refs,
            [
                ("Schedules", format!("remote:{S}:panel:hal.schedules/pane").as_str(), "refresh"),
                ("Token usage", format!("remote:{S}:panel:hal.usage/pane").as_str(), "columns"),
            ],
            "only app-wide non-extension, non-project-scoped panels, with no #ctx"
        );

        // Bare computer place is rejected by computer_entries (no workspace context).
        assert!(computer_entries(&bare, cx).is_err());

        // Offline: keeps the last list (so the sidebar can keep it greyed).
        cx.global_mut::<super::super::Remotes>().mirror.set_servers(vec![
            super::super::mirror::ServerInfo {
                id: S.into(),
                name: "Linux box".into(),
                state: ServerState::Offline,
                initials: None,
                device_id: None,
            },
        ]);
        let while_offline = computer_panels(&bare, "", cx).expect("kept offline");
        assert_eq!(while_offline.len(), 2);
        // A drain before the next Welcome knows nothing of what it grants:
        // what was known stays (it isn't taken for an older computer).
        apply(S, Drained::default(), cx);
        assert_eq!(computer_panels(&bare, "", cx).expect("still kept").len(), 2);

        // That computer's "No project" group (and a draft's place in it):
        // its own refusal, before anything is mounted.
        let group = format!("remote:{S}:{}", proto::PROJECTLESS_KEY);
        let refused = crate::remote::views::NO_PROJECT_PANELS;
        assert_eq!(computer_panels(&group, "", cx).unwrap_err(), refused);
        assert!(computer_panels(&group, "hal.conversation/drawer", cx).is_err());
        // A chat in the group (its summary's project is the group's key):
        // its own sections only, with no project; a draft there, which has
        // no thread yet, is refused.
        let key = proto::PROJECTLESS_KEY;
        let mut chat = crate::computers::mirror::tests::summary("chat-1", key);
        chat.cwd = "/scratch/chat-1".into();
        let remotes = cx.global_mut::<super::super::Remotes>();
        remotes.mirror.apply(S, crate::computers::mirror::tests::synced(Vec::new(), vec![chat]));
        let draft = remotes.acting.sends.new_draft(S, key);
        let chat = format!("remote:{S}:chat-1");
        let sections = computer_panels(&chat, "hal.conversation/drawer", cx).expect("its run");
        let plugins: Vec<&str> = sections.iter().map(|s| s.plugin.as_str()).collect();
        assert_eq!(plugins, ["hal.orchestrator"], "no folder panel");
        assert!(sections[0].summary.contains("run-summary"), "{}", sections[0].summary);
        assert!(!sections[0].panel.contains(key), "{}", sections[0].panel);
        // That computer limits the run to its coordinators: the section and
        // its summary go for the others, whether the list or the thread came
        // first, and a draft there has none.
        let limited = |threads: &[&str]| {
            let mut run = offer("hal.orchestrator", "run");
            run.extension_point = Some("hal.conversation/drawer".into());
            run.scope = proto::PanelScope::Thread;
            run.threads = Some(threads.iter().map(|t| (*t).to_owned()).collect());
            let usage = offer("hal.usage", "pane");
            let catalog = Some(Arc::new(catalog(vec![usage, run])));
            Drained { catalog, ..Drained::default() }
        };
        let runs = |place: &str, cx: &App| {
            computer_panels(place, "hal.conversation/drawer", cx).expect("sections").len()
        };
        let folder = cx.global_mut::<super::super::Remotes>().acting.sends.new_draft(S, "/srv/app");
        let late = format!("remote:{S}:chat-2");
        apply(S, limited(&[]), cx);
        assert_eq!((runs(&chat, cx), runs(&folder, cx)), (0, 0), "no coordinator yet");
        apply(S, limited(&["chat-1", "chat-2"]), cx);
        assert_eq!((runs(&chat, cx), runs(&folder, cx)), (1, 0));
        let summary = crate::computers::mirror::tests::summary("chat-2", "/srv/app");
        let synced = crate::computers::mirror::tests::synced(Vec::new(), vec![summary]);
        cx.global_mut::<super::super::Remotes>().mirror.apply(S, synced);
        assert_eq!(runs(&late, cx), 1, "the list came before the thread");
        assert_eq!(computer_panels(&chat, "", cx).unwrap_err(), refused);
        assert_eq!(computer_entries(&chat, cx).unwrap_err(), refused);
        assert_eq!(computer_panels(&draft, "hal.conversation/drawer", cx).unwrap_err(), refused);

        // Orchestrate on a draft there: only when that computer grants roles
        // and its Orchestrator plugin is on (its catalog offers the run).
        use crate::plugins::runtime::wit::hal::plugin::host::OperationSupport as S_;
        let remotes = cx.global_mut::<super::super::Remotes>();
        let folder_draft = remotes.acting.sends.new_draft(S, "/srv/app");
        let orchestrate =
            |cx: &App| super::super::routing::support(&folder_draft, "orchestrate", cx);
        assert_eq!(orchestrate(cx), S_::Unavailable, "no roles granted");
        let mut granted = crate::computers::mirror::tests::synced(Vec::new(), Vec::new());
        granted.granted = Some(vec![proto::Feature::Roles]);
        cx.global_mut::<super::super::Remotes>().mirror.apply(S, granted);
        assert_eq!(orchestrate(cx), S_::Supported);
        let off = Some(Arc::new(catalog(vec![offer("hal.usage", "pane")])));
        apply(S, Drained { catalog: off, ..Drained::default() }, cx);
        assert_eq!(orchestrate(cx), S_::Unavailable, "its plugin is off there");

        // Older computer: returns an error (sidebar shows nothing).
        apply(S, Drained { access: Some(Access::Older), ..Drained::default() }, cx);
        assert!(computer_panels(&bare, "", cx).is_err());

        // Local place: still an error.
        assert!(computer_panels("/Users/me/app", "", cx).is_err());
    });
}

#[test]
fn welcome_resends_focus_for_a_focused_mounted_view() {
    let mut desktop = Desktop::default();
    desktop.mounts.mount_as(1, MountSpec { show: "panel:p/a".into(), ..MountSpec::default() });
    desktop.focused = Some(1);
    let mut out = ExtOut::default();
    desktop.computer_catalog(Some(proto::Catalog {
        panels: vec![offer("p", "a")],
        ..proto::Catalog::default()
    }));
    desktop.welcome("1", None, &mut out);
    let sent = out.requests();
    assert!(
        sent.iter().any(|(req, _)| *req == Request::FocusView { view: Some(1) }),
        "reconnect restores focus on the mounted view: {sent:?}"
    );
}

#[test]
fn welcome_sends_focus_none_when_no_remote_view_is_focused() {
    let mut desktop = Desktop::default();
    desktop.mounts.mount_as(1, MountSpec { show: "panel:p/a".into(), ..MountSpec::default() });
    let mut out = ExtOut::default();
    desktop.computer_catalog(Some(proto::Catalog {
        panels: vec![offer("p", "a")],
        ..proto::Catalog::default()
    }));
    desktop.welcome("1", None, &mut out);
    let sent = out.requests();
    assert!(
        sent.iter().any(|(req, _)| *req == Request::FocusView { view: None }),
        "connect with local focus tells the host no remote view is focused: {sent:?}"
    );
}

#[test]
fn remote_titles_prefer_exact_entries_then_the_projects_declared_viewer() {
    let remote = RemoteRef::new(S, "example.tools.history:/repo", RemoteProps::default());
    let mut catalog = proto::Catalog {
        entries: vec![proto::EntryOffer {
            plugin: "example.tools".into(),
            reference: remote.reference.clone(),
            title: "History · Demo".into(),
            icon: None,
            detail: None,
            keywords: Vec::new(),
            project: Some("/repo".into()),
        }],
        viewers: vec![proto::ViewerOffer {
            kind: "example.tools.history".into(),
            panel: "example.tools/history".into(),
            title: "Git history".into(),
            project: Some("/repo".into()),
        }],
        ..Default::default()
    };
    assert_eq!(catalog_title(&remote, Some("/repo"), &catalog, &[]), Some("History · Demo"));
    assert_eq!(catalog_title(&remote, Some("/repo-other"), &catalog, &[]), None);
    catalog.entries.clear();
    assert_eq!(catalog_title(&remote, Some("/repo"), &catalog, &[]), Some("Git history"));

    catalog.viewers.clear();
    let names = [proto::PluginName { id: "example.tools".into(), name: "Example tools".into() }];
    assert_eq!(catalog_title(&remote, Some("/repo"), &catalog, &names), Some("Example tools"));
}

/// B's run is this connection's: unknown until it says, said once, and
/// forgotten with the connection.
#[test]
fn the_hosts_run_is_said_once_per_connection() {
    let mut desktop = Desktop::default();
    let mut out = ExtOut::default();
    let boot = |b: &str| Event::TerminalBoot { boot: b.into() };
    // Empty or oversized: ignored.
    desktop.event(boot(""), &mut out);
    desktop.event(boot(&"a".repeat(65)), &mut out);
    assert_eq!(desktop.boot, None);
    desktop.event(boot("run-1"), &mut out);
    assert_eq!(desktop.boot.as_deref(), Some("run-1"));
    desktop.event(boot("run-1"), &mut out);
    assert_eq!(desktop.boot.as_deref(), Some("run-1"));
    // A second, different run on one connection: the connection closes,
    // and nothing of its terminals goes (attach, frames, input) until the
    // next one, whatever it says meanwhile.
    assert!(!out.hung_up());
    desktop.event(boot("run-2"), &mut out);
    assert!(out.hung_up());
    assert_eq!(desktop.boot, None);
    assert!(desktop.terms.attach(5, "term-1").is_none());
    let part = proto::term::TermFramePart::encode(&proto::term::TermFrame {
        handle: 1,
        parts: 1,
        meta: Some(proto::term::FrameMeta { rows: 1, cols: 2, ..Default::default() }),
        ..Default::default()
    });
    desktop.event(Event::TerminalFrame(part), &mut out);
    assert!(
        desktop.terms.input(1, hal_remote_client::terminals::Input::Text("x".into())).is_empty()
    );
    desktop.event(boot("run-2"), &mut out);
    assert_eq!(desktop.boot, None);
    // A new connection starts over.
    desktop.welcome("1", None, &mut out);
    desktop.event(boot("run-2"), &mut out);
    assert_eq!(desktop.boot.as_deref(), Some("run-2"));
    desktop.clear();
    assert_eq!(desktop.boot, None);
}

/// In-memory peer, using the same Welcome and frame path as a running
/// paired computer. Only the peer's advertised grant varies.
struct DesktopPeer {
    channel: proto::secure::Channel,
}

impl DesktopPeer {
    fn connect(events: bool) -> (Session, Self) {
        use hal_remote_client::{Credentials, Options, Secret, ServerPaths};
        use proto::{Feature, ReplyResult, ServerMessage};

        let mut session = Session::new(
            Options {
                device_name: "Client".into(),
                mode: proto::Mode::Full,
                hosts: proto::Hosts::Any,
                features: Feature::ALL.to_vec(),
            },
            Desktop::default(),
        );
        let secret = "0123456789abcdef0123456789abcdef";
        session.set_server(
            ServerPaths {
                server_id: S.into(),
                tailnet: Some("demo.tail.ts.net:7841".into()),
                lan: None,
            },
            Credentials::Device { device_id: "d1".into(), token: Secret::new(secret.into()) },
        );
        let conn = session.conn();
        session.take_effects();
        session.on_open(conn);
        let opening = session
            .take_effects()
            .into_iter()
            .find_map(|effect| match effect {
                hal_remote_client::Effect::Send { frame, .. } => Some(frame),
                _ => None,
            })
            .unwrap();
        let (reply, channel) =
            proto::secure::HostOpening::read(&opening).unwrap().accept(secret).unwrap();
        session.on_binary(conn, &reply);
        let mut peer = Self { channel };
        let hello = peer.take(&mut session).pop().unwrap();
        assert!(matches!(hello.request, Request::Hello { .. }));
        let mut features = vec![Feature::Computer, Feature::DesktopViews];
        if events {
            features.push(Feature::DesktopEvents);
        }
        peer.say(
            &mut session,
            &ServerMessage::Reply {
                id: hello.id,
                result: ReplyResult::Ok(Response::Welcome(proto::Welcome {
                    protocol: proto::PROTOCOL,
                    host_name: "Demo host".into(),
                    host_version: "1".into(),
                    device_id: "d1".into(),
                    mac_id: S.into(),
                    tailnet: Some("demo.tail.ts.net:7841".into()),
                    lan_port: None,
                    plugins: vec![],
                    features,
                    token: None,
                    catalog: None,
                    computer_catalog: Some(catalog(vec![offer("p", "a")])),
                })),
            },
        );
        Desktop::mount(
            &mut session,
            1,
            MountSpec { show: "panel:p/a".into(), ..Default::default() },
        );
        let input = NodeKind::TextInput {
            id: "q".into(),
            placeholder: String::new(),
            max_lines: 1,
            value: Some(String::new()),
            edit: 0,
            reset: 0,
            intercept: if events { vec!["enter".into()] } else { Vec::new() },
        };
        peer.say(
            &mut session,
            &ServerMessage::Event(Event::View {
                view: 1,
                rev: 1,
                plugin: "p".into(),
                nodes: vec![node(input, vec![])],
            }),
        );
        peer.take(&mut session);
        assert!(session.ready());
        (session, peer)
    }

    fn say(&mut self, session: &mut Session, message: &proto::ServerMessage) {
        for frame in self.channel.seal_json(message).unwrap() {
            session.on_binary(session.conn(), &frame);
        }
    }

    fn take(&mut self, session: &mut Session) -> Vec<proto::ClientMessage> {
        session
            .take_effects()
            .into_iter()
            .filter_map(|effect| match effect {
                hal_remote_client::Effect::Send { frame, .. } => {
                    self.channel.open_json(&frame).unwrap()
                }
                _ => None,
            })
            .collect()
    }
}

#[test]
fn payload_requests_need_the_grant_and_the_current_connection() {
    for events in [false, true] {
        let (mut session, mut peer) = DesktopPeer::connect(events);
        let generation = session.ext().mounts.generation();
        let send = |session: &mut Session, generation| {
            Desktop::split(session, 1, generation, "s".into(), vec![0.25, 0.75]);
            Desktop::input_key(session, 1, generation, "q".into(), "enter".into(), "ab".into(), 2);
            Desktop::hover(session, 1, generation, "h".into(), true);
            Desktop::slide(session, 1, generation, "idle".into(), 3);
            Desktop::drop(
                session,
                1,
                generation,
                2,
                "target".into(),
                "absent".into(),
                proto::DropEdge::Center,
                false,
            );
            Desktop::drop(
                session,
                1,
                generation,
                1,
                "target".into(),
                "row".into(),
                proto::DropEdge::Top,
                false,
            );
        };
        send(&mut session, generation - 1);
        assert!(peer.take(&mut session).is_empty());
        send(&mut session, generation);
        let requests: Vec<_> = peer.take(&mut session).into_iter().map(|m| m.request).collect();
        if events {
            assert_eq!(
                requests,
                [
                    Request::ViewSplit { view: 1, split: "s".into(), sizes: vec![0.25, 0.75] },
                    Request::ViewInputKey {
                        view: 1,
                        input: "q".into(),
                        key: "enter".into(),
                        text: "ab".into(),
                        cursor: 2,
                        seq: 1,
                        reset: 0,
                    },
                    Request::ViewHover { view: 1, action: "h".into(), hovered: true },
                    Request::ViewSlide { view: 1, slider: "idle".into(), stop: 3 },
                    Request::ViewDrop {
                        view: 1,
                        from: 1,
                        target: "target".into(),
                        payload: "row".into(),
                        edge: proto::DropEdge::Top,
                        reference: false,
                    },
                ]
            );
        } else {
            assert!(requests.is_empty());
        }
    }
}

#[test]
fn pacing_keeps_the_latest_of_each() {
    let mut pace = Pacing::default();
    assert!(pace.is_empty());
    pace.hover("h".into(), true);
    pace.hover("h".into(), false);
    pace.slide("idle".into(), 2);
    pace.slide("idle".into(), 5);
    pace.slide("idle".into(), 3);
    assert!(!pace.is_empty());
    assert_eq!(
        pace.take(),
        [
            Paced::Hover { action: "h".into(), hovered: false },
            Paced::Slide { slider: "idle".into(), stop: 3 },
        ]
    );
    assert!(pace.is_empty());
    assert!(pace.take().is_empty());
}

#[test]
fn sent_leaves_out_what_the_computer_has() {
    let mut sent = Sent::default();
    assert!(!sent.hover("h", false), "never told it's hovered: an in and out in one frame");
    assert!(sent.hover("h", true));
    assert!(!sent.hover("h", true));
    assert!(sent.hover("h", false));
    assert!(sent.slide("idle", 3));
    assert!(!sent.slide("idle", 3));
    assert!(sent.slide("idle", 4));
}

#[test]
fn hovers_and_stops_that_couldnt_go_go_with_the_next() {
    let (mut session, mut peer) = DesktopPeer::connect(true);
    let generation = session.ext().mounts.generation();
    // A stale connection's: not sent, so not counted as the computer's.
    Desktop::hover(&mut session, 1, generation - 1, "h".into(), true);
    Desktop::slide(&mut session, 1, generation - 1, "idle".into(), 3);
    assert!(peer.take(&mut session).is_empty());
    Desktop::hover(&mut session, 1, generation, "h".into(), true);
    Desktop::slide(&mut session, 1, generation, "idle".into(), 3);
    Desktop::hover(&mut session, 1, generation, "h".into(), true);
    Desktop::slide(&mut session, 1, generation, "idle".into(), 3);
    let requests: Vec<_> = peer.take(&mut session).into_iter().map(|m| m.request).collect();
    assert_eq!(
        requests,
        [
            Request::ViewHover { view: 1, action: "h".into(), hovered: true },
            Request::ViewSlide { view: 1, slider: "idle".into(), stop: 3 },
        ]
    );
}

#[test]
fn a_hover_or_stop_the_computer_refused_goes_again() {
    use proto::{ReplyResult, ServerMessage};
    let (mut session, mut peer) = DesktopPeer::connect(true);
    let generation = session.ext().mounts.generation();
    let refuse = |peer: &mut DesktopPeer, session: &mut Session, id| {
        let result = ReplyResult::Error("too many events at once".into());
        peer.say(session, &ServerMessage::Reply { id, result });
    };
    Desktop::hover(&mut session, 1, generation, "h".into(), true);
    Desktop::slide(&mut session, 1, generation, "idle".into(), 3);
    let sent = peer.take(&mut session);
    assert_eq!(sent.len(), 2);
    for message in &sent {
        refuse(&mut peer, &mut session, message.id);
    }
    assert!(session.ext().paced_asked.is_empty());
    // Not the computer's: the same go again, and once answered, don't.
    Desktop::hover(&mut session, 1, generation, "h".into(), true);
    Desktop::slide(&mut session, 1, generation, "idle".into(), 3);
    let again = peer.take(&mut session);
    assert_eq!(again.len(), 2);
    for message in &again {
        peer.say(
            &mut session,
            &ServerMessage::Reply { id: message.id, result: ReplyResult::Ok(Response::Done) },
        );
    }
    Desktop::hover(&mut session, 1, generation, "h".into(), true);
    Desktop::slide(&mut session, 1, generation, "idle".into(), 3);
    assert!(peer.take(&mut session).is_empty());
    // A refused "out" leaves it hovered there: the next "out" goes.
    Desktop::hover(&mut session, 1, generation, "h".into(), false);
    let out = peer.take(&mut session);
    refuse(&mut peer, &mut session, out[0].id);
    Desktop::hover(&mut session, 1, generation, "h".into(), false);
    assert_eq!(peer.take(&mut session).len(), 1);
}

#[test]
fn a_refusal_doesnt_undo_what_was_sent_since() {
    let mut sent = Sent::default();
    assert!(sent.hover("h", true));
    assert!(sent.hover("h", false));
    sent.refused(&Paced::Hover { action: "h".into(), hovered: true });
    assert!(!sent.hover("h", false), "the later out stands");
    assert!(sent.slide("idle", 3));
    assert!(sent.slide("idle", 4));
    sent.refused(&Paced::Slide { slider: "idle".into(), stop: 3 });
    assert!(!sent.slide("idle", 4), "the later stop stands");
}

#[test]
fn behaviours_are_held_per_view_and_cleared_on_welcome() {
    let mut desktop = Desktop::default();
    for view in [1, 2] {
        desktop.mounts.mount_as(view, MountSpec { show: "panel:p/a".into(), ..Default::default() });
    }
    welcomed(&mut desktop, vec![offer("p", "a")]);
    let mut out = ExtOut::default();
    let behaviours = |prefix: &str| proto::Behaviours {
        sliders: vec![proto::SliderOffer { prefix: prefix.into(), stops: 4 }],
        list_drops: vec![],
    };
    desktop.event(Event::ViewBehaviours { view: 1, behaviours: behaviours("a") }, &mut out);
    desktop.event(Event::ViewBehaviours { view: 2, behaviours: behaviours("b") }, &mut out);
    desktop.event(Event::ViewBehaviours { view: 3, behaviours: behaviours("missing") }, &mut out);
    let drained: HashMap<_, _> =
        desktop.take(S, Some(true), true, TermAccess::default()).behaviours.into_iter().collect();
    assert_eq!(drained, HashMap::from([(1, behaviours("a")), (2, behaviours("b"))]));
    desktop.event(Event::ViewBehaviours { view: 1, behaviours: behaviours("was") }, &mut out);
    welcomed(&mut desktop, vec![offer("p", "a")]);
    assert!(desktop.take(S, Some(true), true, TermAccess::default()).behaviours.is_empty());
    desktop.event(Event::ViewBehaviours { view: 1, behaviours: behaviours("invalid") }, &mut out);
    assert!(desktop.take(S, Some(true), false, TermAccess::default()).behaviours.is_empty());
}

#[test]
fn a_replaced_link_clears_held_behaviours_and_pacing() {
    let app = crate::plugins::registry::tests::bare_app();
    app.update(|cx| {
        let mut mounted = held(S);
        mounted.events = true;
        mounted.pacing.hover("h".into(), true);
        panels(cx).held.insert(1, mounted);
        apply(
            S,
            Drained {
                access: Some(Access::Granted),
                behaviours: vec![(
                    1,
                    proto::Behaviours {
                        sliders: vec![proto::SliderOffer { prefix: "idle".into(), stops: 8 }],
                        list_drops: vec![proto::ListDropOffer {
                            prefix: "tabs".into(),
                            horizontal: true,
                        }],
                    },
                )],
                ..Default::default()
            },
            cx,
        );
        assert_eq!(slider(1, "idle:3", cx).map(|slider| slider.stop), Some(3));
        assert_eq!(list_axis(1, "tabs:first", cx), Some(t::Axis::Horizontal));
        relinked(S, cx);
        assert!(slider(1, "idle:3", cx).is_none());
        assert!(list_axis(1, "tabs:first", cx).is_none());
        let held = &cx.global::<Panels>().held[&1];
        assert!(!held.events && held.pacing.is_empty());
    });
}

#[test]
fn dragged_references_are_qualified_as_the_computers() {
    let context = RemoteProps {
        project: Some("/site".into()),
        thread: Some("t1".into()),
        ..Default::default()
    };
    let qualify = |r| qualify_reference(S, &context, r);
    assert_eq!(qualify("thread:t1"), Some(format!("thread:remote:{S}:t1")));
    assert_eq!(
        qualify("file:/site/a.rs").and_then(|r| parse(&r)),
        Some(RemoteRef::new(S, "file:/site/a.rs", context.clone()))
    );
    assert_eq!(qualify("https://x"), Some("https://x".into()));
    assert_eq!(qualify("HTTPS://x"), Some("HTTPS://x".into()));
    assert!(qualify("mention:task:T").is_none());
    assert!(qualify(":bad").is_none());
}

/// Before a computer's catalog is in (offline since this app started), its
/// terminals are still called "Terminal" and "New terminal", as local ones
/// are; other panes have no title yet.
#[gpui::test]
fn an_unknown_computers_terminal_is_still_a_terminal(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let terminal = format!("remote:{S}:terminal:term-x-1");
        assert_eq!(computer_title(&terminal, cx).as_deref(), Some("Terminal"));
        let new = format!("remote:{S}:terminal:new");
        assert_eq!(computer_title(&new, cx).as_deref(), Some("New terminal"));
        assert_eq!(computer_title(&format!("remote:{S}:panel:hal.git/history"), cx), None);
        // A file a link opened is called by its name, as a local one is.
        let file = format!("remote:{S}:file:/srv/app/notes.md:61");
        assert_eq!(computer_title(&file, cx).as_deref(), Some("notes.md:61"));
    });
}

/// An unknown computer's name starts a sentence with a capital; a
/// computer's own name is left as its user wrote it.
#[test]
fn an_unknown_computer_starts_a_sentence_capitalised() {
    assert_eq!(super::sentence_start("another computer"), "Another computer");
    assert_eq!(super::sentence_start("pi-box"), "pi-box");
}

/// A tree of `view` showing files `files` (by handle), as the store hands it over.
fn file_tree(view: u64, files: &[u32]) -> Tree {
    let mut nodes = vec![node(NodeKind::Container, (1u32..).take(files.len()).collect())];
    nodes.extend(
        files.iter().map(|&file| node(NodeKind::FileText { file, line_numbers: true }, vec![])),
    );
    Tree {
        view,
        generation: 0,
        events: false,
        plugin: "p".into(),
        nodes: super::super::panel_nodes::tree(S, &nodes, false),
        inputs: HashMap::new(),
        resets: Vec::new(),
    }
}

fn file_nodes(file: u32) -> Vec<proto::ViewNode> {
    vec![node(NodeKind::FileText { file, line_numbers: true }, vec![])]
}

fn file_scrolls(desktop: &mut Desktop) -> Vec<(u64, u32, Go)> {
    let effects = desktop.take(S, Some(true), false, TermAccess::default()).effects;
    effects
        .into_iter()
        .filter_map(|e| match e {
            Effect::FileScroll { view, file, go } => Some((view, file, go)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_file_line_reaches_only_a_live_view_whose_tree_shows_the_file() {
    let mut desktop = Desktop::default();
    desktop.mounts.mount_as(1, MountSpec { show: "file:/p/a.rs".into(), ..MountSpec::default() });
    welcomed(&mut desktop, Vec::new());
    let mut out = ExtOut::default();
    let go = |view, file, line| Event::FileViewScroll { view, file, line, reveal: false };
    let tree =
        |rev, file| Event::View { view: 1, rev, plugin: "p".into(), nodes: file_nodes(file) };
    let at = |line| Go { line, reveal: false };
    // Not mounted: nothing.
    desktop.event(go(99, 3, 40), &mut out);
    assert!(file_scrolls(&mut desktop).is_empty());
    // Before the tree showing it (the host sends effects first): it goes
    // with that tree, in order.
    desktop.event(go(1, 3, 40), &mut out);
    assert!(file_scrolls(&mut desktop).is_empty());
    desktop.event(tree(1, 3), &mut out);
    assert_eq!(file_scrolls(&mut desktop), [(1, 3, at(40))]);
    // Shown: at once.
    desktop.event(go(1, 3, 41), &mut out);
    assert_eq!(file_scrolls(&mut desktop), [(1, 3, at(41))]);
    // A file the next tree doesn't show either: dropped, and a later tree
    // that does doesn't bring it back.
    desktop.event(go(1, 4, 7), &mut out);
    desktop.event(tree(2, 3), &mut out);
    desktop.event(tree(3, 4), &mut out);
    assert!(file_scrolls(&mut desktop).is_empty());
    // However many unshown files are named, one waits per view.
    for file in 10..1_000 {
        desktop.event(go(1, file, 1), &mut out);
    }
    assert_eq!(desktop.early.len(), 1);
    assert!(file_scrolls(&mut desktop).is_empty());
    // Waiting to be offered again: dropped, and what waited goes.
    desktop
        .event(Event::ViewGone { view: 1, reason: "not now".into(), not_offered: true }, &mut out);
    assert!(desktop.early.is_empty());
    desktop.event(go(1, 4, 9), &mut out);
    assert!(desktop.early.is_empty() && file_scrolls(&mut desktop).is_empty());
}

#[test]
fn a_line_outside_the_part_held_pages_it_in() {
    let mut held = held(S);
    held.shows = vec![3];
    let size = u64::from(proto::MAX_FILE_LINES);
    // In the first part: it stays, with the cursor on the line.
    assert!(held.go(3, Go { line: 40, reveal: false }));
    assert_eq!((held.navs[&3].want, held.navs[&3].cursor), (0, Some(40)));
    // Far down: the part around it.
    assert!(held.go(3, Go { line: 9_000, reveal: true }));
    let nav = &held.navs[&3];
    assert_eq!((nav.want, nav.cursor), (9_000 - size / 2, Some(9_000)));
    assert_eq!(nav.go, Some(Go { line: 9_000, reveal: true }));
    // Within that part again: no new request.
    assert!(held.go(3, Go { line: 9_000 + size / 4, reveal: true }));
    assert_eq!(held.navs[&3].want, 9_000 - size / 2);
    // Past the lines last heard of: not clamped (the file may have grown).
    held.files.insert(3, Text { total: 800, ..Text::default() });
    assert!(held.go(3, Go { line: 1_557, reveal: true }));
    assert_eq!(held.navs[&3].cursor, Some(1_557));
    // A file its tree doesn't show, or a view that's gone: nothing kept.
    assert!(!held.go(4, Go { line: 1, reveal: false }));
    assert!(!held.navs.contains_key(&4));
    held.gone = Some(("closed".into(), false));
    assert!(!held.go(3, Go { line: 2, reveal: false }));
}

#[test]
fn a_file_that_leaves_and_comes_back_or_a_gone_view_starts_afresh() {
    let mut panels = Panels::default();
    panels.held.insert(1, held(S));
    let mut touched = HashSet::new();
    panels.keep_views(S, vec![file_tree(1, &[3])], Vec::new(), &mut touched);
    let held = panels.held.get_mut(&1).unwrap();
    held.files.insert(3, Text { start: 5_750, total: 9_000, ..Text::default() });
    assert!(held.go(3, Go { line: 6_000, reveal: false }));
    // Gone from the tree: its part and place go with it.
    panels.keep_views(S, vec![file_tree(1, &[4])], Vec::new(), &mut touched);
    assert!(!panels.held[&1].files.contains_key(&3) && !panels.held[&1].navs.contains_key(&3));
    // Back: asked for afresh, so a go to line pages in and scrolls again.
    panels.keep_views(S, vec![file_tree(1, &[3])], Vec::new(), &mut touched);
    assert!(panels.held.get_mut(&1).unwrap().go(3, Go { line: 10, reveal: false }));
    assert!(!panels.held[&1].files.contains_key(&3), "fetched again when drawn");
    // The view goes: so does everything about its files.
    let gone = mounts::Gone { view: 1, reason: "closed".into(), waiting: false };
    panels.keep_gone(S, vec![gone], &mut touched);
    let held = &panels.held[&1];
    assert!(held.shows.is_empty() && held.navs.is_empty() && held.files.is_empty());
}

#[gpui::test]
fn a_line_for_another_computers_view_moves_nothing(cx: &mut gpui::TestAppContext) {
    let app = crate::plugins::registry::tests::bare_app();
    let _ = cx;
    app.update(|cx| {
        let mut other = held("fedcba9876543210");
        other.shows = vec![3];
        let mut store = Panels::default();
        store.held.insert(2, other);
        cx.set_global(store);
        let effect = Effect::FileScroll { view: 2, file: 3, go: Go { line: 9, reveal: false } };
        apply(S, Drained { effects: vec![effect], ..Drained::default() }, cx);
        assert!(panels(cx).held[&2].navs.is_empty());
    });
}

#[gpui::test]
fn a_view_scrolls_to_a_line_once_its_part_is_here(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let mut held = held(S);
        held.shows = vec![3];
        let lines = |start: u64, n: u64| Text {
            lines: (start..start + n).map(|i| SharedString::from(format!("line {i}"))).collect(),
            total: 9_000,
            start,
            ..Text::default()
        };
        held.files.insert(3, lines(0, 500));
        held.navs.insert(3, FileNav { asked: Some(0), ..FileNav::default() });
        let mut store = Panels::default();
        store.held.insert(1, held);
        cx.set_global(store);
        // Far down: asked for, and the scroll waits for its lines.
        panels(cx).held.get_mut(&1).unwrap().go(3, Go { line: 6_000, reveal: false });
        let (text, nav) = file(1, 3, true, gpui::px(20.), cx).unwrap();
        assert_eq!((text.start, nav.asked), (0, Some(5_750)));
        assert!(nav.go.is_some(), "not before its lines are here");
        assert!(panels(cx).held[&1].files[&3].asking);
        // They came: it scrolls, once.
        panels(cx).held.get_mut(&1).unwrap().files.insert(3, lines(5_750, 500));
        let (text, nav) = file(1, 3, true, gpui::px(20.), cx).unwrap();
        assert_eq!((text.start, nav.cursor, nav.go), (5_750, Some(6_000), None));
        assert!(!panels(cx).held[&1].files[&3].asking, "nothing more asked");
        // Offline, a part not here is asked for once it may ask.
        panels(cx).held.get_mut(&1).unwrap().go(3, Go { line: 10, reveal: true });
        let (_, nav) = file(1, 3, false, gpui::px(20.), cx).unwrap();
        assert_eq!((nav.asked, nav.go.is_some()), (Some(5_750), true));
    });
}

/// One view (1) of `S` showing file 3, held as the app holds it.
fn file_view_app(cx: &mut App) {
    let mut held = held(S);
    held.shows = vec![3];
    let mut store = Panels::default();
    store.held.insert(1, held);
    cx.set_global(store);
}

/// The request file 3 of view 1 waits for, as [`file`] made it.
fn asked_now(cx: &mut App) -> FileAsk {
    let held = &panels(cx).held[&1];
    let (text, nav) = (&held.files[&3], &held.navs[&3]);
    assert!(text.asking, "a request is out");
    FileAsk {
        view: 1,
        file: 3,
        generation: held.generation,
        token: text.fetch,
        start: nav.asked.unwrap(),
        count: proto::MAX_FILE_LINES,
    }
}

fn part(start: u64, lines: std::ops::Range<u64>, total: u64) -> Fetched {
    Fetched::Reply(Ok(Response::FileLines {
        start,
        lines: lines.map(|i| format!("line {i}")).collect(),
        total,
        done: true,
        language: None,
    }))
}

#[gpui::test]
fn a_line_past_the_end_goes_to_the_last_one_once(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        file_view_app(cx);
        panels(cx).held.get_mut(&1).unwrap().go(3, Go { line: 6_000, reveal: false });
        file(1, 3, true, gpui::px(20.), cx);
        // The file has 5,750 lines: none from there. The part with its
        // last line is asked for, and gone to.
        let asked = asked_now(cx);
        assert_eq!(asked.start, 5_750);
        assert!(came(panels(cx), asked, None, part(5_750, 0..0, 5_750), None));
        let (_, nav) = file(1, 3, true, gpui::px(20.), cx).unwrap();
        assert_eq!((nav.asked, nav.cursor), (Some(5_499), Some(5_749)));
        assert_eq!(nav.go.map(|g| g.line), Some(5_749));
        // It shrank meanwhile: empty again. It settles, asking nothing more.
        let asked = asked_now(cx);
        assert!(came(panels(cx), asked, None, part(5_499, 0..0, 100), None));
        for _ in 0..3 {
            file(1, 3, true, gpui::px(20.), cx);
        }
        let held = &panels(cx).held[&1];
        assert_eq!(held.navs[&3].asked, Some(5_499));
        assert!(!held.files[&3].asking, "no more requests");
        // A new line gone to may recover once again.
        panels(cx).held.get_mut(&1).unwrap().go(3, Go { line: 6_000, reveal: false });
        file(1, 3, true, gpui::px(20.), cx);
        let asked = asked_now(cx);
        assert!(came(panels(cx), asked, None, part(5_750, 0..0, 5_750), None));
        let (_, nav) = file(1, 3, true, gpui::px(20.), cx).unwrap();
        assert_eq!(nav.asked, Some(5_499));
        let asked = asked_now(cx);
        assert!(came(panels(cx), asked, None, part(5_499, 5_499..5_750, 5_750), None));
        let (_, nav) = file(1, 3, true, gpui::px(20.), cx).unwrap();
        assert_eq!((nav.cursor, nav.go), (Some(5_749), None));
    });
}

#[gpui::test]
fn a_line_in_an_empty_file_settles_at_its_top(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        file_view_app(cx);
        panels(cx).held.get_mut(&1).unwrap().go(3, Go { line: 6_000, reveal: false });
        file(1, 3, true, gpui::px(20.), cx);
        let asked = asked_now(cx);
        assert!(came(panels(cx), asked, None, part(5_750, 0..0, 0), None));
        let (_, nav) = file(1, 3, true, gpui::px(20.), cx).unwrap();
        assert_eq!((nav.want, nav.cursor, nav.go), (0, None, None));
        // Its top is asked for once, and then nothing more.
        let asked = asked_now(cx);
        assert_eq!(asked.start, 0);
        assert!(came(panels(cx), asked, None, part(0, 0..0, 0), None));
        let (text, _) = file(1, 3, true, gpui::px(20.), cx).unwrap();
        assert_eq!((text.start, text.lines.len()), (0, 0));
        assert!(!panels(cx).held[&1].files[&3].asking);
    });
}

#[gpui::test]
fn only_the_part_asked_for_by_that_very_request_is_taken(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        file_view_app(cx);
        panels(cx).held.get_mut(&1).unwrap().go(3, Go { line: 1_000, reveal: false });
        file(1, 3, true, gpui::px(20.), cx);
        let asked = asked_now(cx);
        assert_eq!(asked.start, 750);
        // Another part: refused, kept nowhere.
        assert!(came(panels(cx), asked, None, part(0, 0..500, 9_000), None));
        let text = &panels(cx).held[&1].files[&3];
        assert!(text.error.is_some() && text.lines.is_empty(), "something else");
        // More lines than asked for, or numbers past a u64: refused too.
        for (start, reply) in
            [(750, part(750, 750..1_251, 9_000)), (u64::MAX - 2, part(u64::MAX - 2, 0..2, 9_000))]
        {
            let held = panels(cx).held.get_mut(&1).unwrap();
            held.files.insert(3, Text { stale: true, ..Text::default() });
            held.navs.get_mut(&3).unwrap().want = start;
            file(1, 3, true, gpui::px(20.), cx);
            let asked = asked_now(cx);
            assert!(came(panels(cx), asked, None, reply, None));
            assert!(panels(cx).held[&1].files[&3].lines.is_empty());
        }
        // The file left the tree and came back while one was out: the reply
        // to the old entry's request is not the new one's.
        let held = panels(cx).held.get_mut(&1).unwrap();
        held.files.insert(3, Text { stale: true, ..Text::default() });
        held.navs.get_mut(&3).unwrap().want = 750;
        file(1, 3, true, gpui::px(20.), cx);
        let old = asked_now(cx);
        panels(cx).held.get_mut(&1).unwrap().files.remove(&3);
        file(1, 3, true, gpui::px(20.), cx);
        let new = asked_now(cx);
        assert_ne!(old.token, new.token);
        assert!(!came(panels(cx), old, None, part(750, 750..1_250, 9_000), None));
        assert!(panels(cx).held[&1].files[&3].asking, "still waits for its own");
        // Its own: taken, from where it asked.
        assert!(came(panels(cx), new, None, part(750, 750..1_250, 9_000), None));
        let text = &panels(cx).held[&1].files[&3];
        assert_eq!((text.start, text.lines.len(), text.asking), (750, 500, false));
    });
}

#[test]
fn only_the_part_asked_for_is_taken() {
    let reply = |start, n: usize| Response::FileLines {
        start,
        lines: vec![String::new(); n],
        total: 0,
        done: true,
        language: None,
    };
    assert!(part_asked(&reply(500, 500), 500, 500));
    assert!(!part_asked(&reply(0, 10), 500, 500), "another part");
    assert!(!part_asked(&reply(500, 501), 500, 500), "more than asked for");
    assert!(!part_asked(&reply(u64::MAX - 2, 2), u64::MAX - 2, 500), "line numbers past a u64");
    assert!(!part_asked(&Response::Done, 0, 500));
}

#[test]
fn a_line_is_scrolled_to_as_this_devices_viewer_does() {
    // A few rows of context above a line gone to.
    assert_eq!(scroll_row(100, false, Some((90, 120)), Some(31)), Some(97));
    assert_eq!(scroll_row(1, false, None, None), Some(0));
    // A match in view stays put; one out of view lands a third down.
    assert_eq!(scroll_row(100, true, Some((90, 120)), Some(31)), None);
    assert_eq!(scroll_row(200, true, Some((90, 119)), Some(30)), Some(190));
    // In a part just paged in: a third of a page down too.
    assert_eq!(scroll_row(200, true, None, Some(36)), Some(188));
    assert_eq!(scroll_row(200, true, None, None), Some(197), "nothing drawn yet");
    // Rows of a part: past its end, its last row; above it, none.
    assert_eq!(row_of(6_000, 5_750, 500), Some(250));
    assert_eq!(row_of(9_999, 5_750, 500), Some(499));
    assert_eq!(row_of(10, 5_750, 500), None);
    assert_eq!(row_of(0, 0, 0), None);
    assert_eq!(window(499, 0), 0);
    assert_eq!(window(500, 0), 250);
    assert_eq!(window(100, 5_000), 0);
}

/// Rows `top..=bottom` in view of rows 20 px tall, as a test draws them.
fn in_view(top: usize, bottom: usize) -> impl Fn(&gpui::ScrollHandle) -> Drawn {
    move |_: &gpui::ScrollHandle| Drawn {
        rows: Some((top, bottom)),
        row_h: Some(gpui::px(20.)),
        page: Some(40),
        view_h: 800.,
    }
}

/// File 3 of view 1 holding lines `start..start + n` of a file of `total`,
/// drawn there.
fn holding(start: u64, n: u64, total: u64, cx: &mut App) {
    file_view_app(cx);
    let held = panels(cx).held.get_mut(&1).unwrap();
    held.files.insert(
        3,
        Text {
            lines: (start..start + n).map(|i| SharedString::from(format!("line {i}"))).collect(),
            total,
            start,
            ..Text::default()
        },
    );
    held.navs.insert(
        3,
        FileNav {
            want: start,
            asked: Some(start),
            drawn: Some(start),
            scroll: Some(gpui::ScrollHandle::new()),
            ..FileNav::default()
        },
    );
}

/// The scroll page file 3 of view 1 waits for.
fn paged_now(cx: &mut App) -> (FileAsk, Page) {
    let held = &panels(cx).held[&1];
    let (text, nav) = (&held.files[&3], &held.navs[&3]);
    assert!(text.asking, "a request is out");
    let page = nav.paging.expect("a scroll page");
    let asked = FileAsk {
        view: 1,
        file: 3,
        generation: held.generation,
        token: text.fetch,
        start: page.start,
        count: page.count,
    };
    (asked, page)
}

#[gpui::test]
fn scrolling_near_an_end_pages_in_the_lines_past_it_once(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        holding(0, 500, 2_000, cx);
        // Far from either end: nothing.
        file_drawn(1, 3, true, in_view(100, 140), cx);
        assert!(!panels(cx).held[&1].files[&3].asking);
        // Near the bottom: the next part, asked for once however often it
        // draws meanwhile.
        file_drawn(1, 3, true, in_view(330, 370), cx);
        let (asked, page) = paged_now(cx);
        assert_eq!(page, Page { start: 500, count: 500, before: false });
        for _ in 0..3 {
            file_drawn(1, 3, true, in_view(400, 440), cx);
        }
        assert_eq!(paged_now(cx).0.token, asked.token);
        // It came: joined below, nothing on screen moves.
        assert!(came(panels(cx), asked, Some(page), part(500, 500..1_000, 2_000), None));
        let (text, nav) = file_drawn(1, 3, true, in_view(400, 440), cx).unwrap();
        assert_eq!((text.start, text.lines.len(), nav.shift), (0, 1_000, 0));
        assert_eq!(&*text.lines[999], "line 999");
        assert!(nav.paging.is_none() && !panels(cx).held[&1].files[&3].asking);
    });
}

#[gpui::test]
fn what_is_on_screen_stays_put_as_pages_join_and_drop(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        holding(0, 500, 10_000, cx);
        let scroll = |cx: &mut App| panels(cx).held[&1].navs[&3].scroll.clone().unwrap();
        file_drawn(1, 3, true, in_view(100, 140), cx);
        // Down to line 1,500: three parts held, none dropped.
        for end in [500, 1_000] {
            file_drawn(1, 3, true, in_view(end - 50, end - 10), cx);
            let (asked, page) = paged_now(cx);
            assert!(came(
                panels(cx),
                asked,
                Some(page),
                part(end as u64, end as u64..end as u64 + 500, 10_000),
                None
            ));
            let (_, nav) = file_drawn(1, 3, true, in_view(end - 50, end - 10), cx).unwrap();
            assert_eq!(nav.shift, 0);
        }
        // The next: the top part goes, and the scroll moves up by its rows.
        scroll(cx).set_offset(gpui::point(gpui::px(0.), gpui::px(-29_000.)));
        file_drawn(1, 3, true, in_view(1_450, 1_490), cx);
        let (asked, page) = paged_now(cx);
        assert_eq!(page.start, 1_500);
        assert!(came(panels(cx), asked, Some(page), part(1_500, 1_500..2_000, 10_000), None));
        let (text, _) = file_drawn(1, 3, true, in_view(950, 990), cx).unwrap();
        assert_eq!((text.start, text.lines.len()), (500, MAX_HELD));
        assert_eq!(&*text.lines[0], "line 500");
        assert_eq!(scroll(cx).offset().y, gpui::px(-29_000. + 500. * 20.));
        let nav = &panels(cx).held[&1].navs[&3];
        assert_eq!((nav.want, nav.asked, nav.drawn), (500, Some(500), Some(500)));
        // Back up: the lines above join, the bottom part goes, and the
        // scroll moves down by the rows added.
        scroll(cx).set_offset(gpui::point(gpui::px(0.), gpui::px(-1_000.)));
        file_drawn(1, 3, true, in_view(50, 90), cx);
        let (asked, page) = paged_now(cx);
        assert_eq!(page, Page { start: 0, count: 500, before: true });
        assert!(came(panels(cx), asked, Some(page), part(0, 0..500, 10_000), None));
        let (text, _) = file_drawn(1, 3, true, in_view(550, 590), cx).unwrap();
        assert_eq!((text.start, text.lines.len()), (0, MAX_HELD));
        assert_eq!(&*text.lines[1_499], "line 1499");
        assert_eq!(scroll(cx).offset().y, gpui::px(-1_000. - 500. * 20.));
    });
}

#[gpui::test]
fn memory_stays_bounded_scrolling_through_a_long_file(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let total = 20_000;
        holding(0, 500, total, cx);
        loop {
            let len = panels(cx).held[&1].files[&3].lines.len();
            file_drawn(1, 3, true, in_view(len - 40, len - 1), cx);
            if !panels(cx).held[&1].files[&3].asking {
                break;
            }
            let (asked, page) = paged_now(cx);
            let to = (page.start + 500).min(total);
            assert!(came(
                panels(cx),
                asked,
                Some(page),
                part(page.start, page.start..to, total),
                None
            ));
            // The draw that keeps what is on screen steady.
            file_drawn(1, 3, true, in_view(0, 0), cx);
            let text = &panels(cx).held[&1].files[&3];
            assert!(text.lines.len() <= MAX_HELD);
            assert_eq!(&*text.lines[0], format!("line {}", text.start));
        }
        let text = &panels(cx).held[&1].files[&3];
        assert_eq!((text.start, text.lines.len()), (total - MAX_HELD as u64, MAX_HELD));
    });
}

#[gpui::test]
fn nothing_is_paged_in_past_the_files_own_ends(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        // Its first lines, at the top: nothing above.
        holding(0, 500, 2_000, cx);
        file_drawn(1, 3, true, in_view(0, 40), cx);
        assert!(!panels(cx).held[&1].files[&3].asking);
        // Its last lines, at the bottom: nothing below.
        holding(1_500, 500, 2_000, cx);
        file_drawn(1, 3, true, in_view(460, 499), cx);
        assert!(!panels(cx).held[&1].files[&3].asking);
        // A short file, all of it held: nothing either way.
        holding(0, 30, 30, cx);
        file_drawn(1, 3, true, in_view(0, 29), cx);
        assert!(!panels(cx).held[&1].files[&3].asking);
        // Offline: nothing asked.
        holding(0, 500, 2_000, cx);
        file_drawn(1, 3, false, in_view(460, 499), cx);
        assert!(!panels(cx).held[&1].files[&3].asking);
        // Nothing more came past the end (the file shrank): the count
        // follows, and nothing more is asked.
        file_drawn(1, 3, true, in_view(460, 499), cx);
        let (asked, page) = paged_now(cx);
        assert!(came(panels(cx), asked, Some(page), part(500, 0..0, 500), None));
        file_drawn(1, 3, true, in_view(460, 499), cx);
        let text = &panels(cx).held[&1].files[&3];
        assert_eq!((text.total, text.asking), (500, false));
    });
}

#[gpui::test]
fn a_line_gone_to_wins_over_a_scroll_page_in_flight(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        holding(0, 500, 9_000, cx);
        file_drawn(1, 3, true, in_view(460, 499), cx);
        let (asked, page) = paged_now(cx);
        // Gone to far down meanwhile: its part is asked for at once.
        panels(cx).held.get_mut(&1).unwrap().go(3, Go { line: 6_000, reveal: false });
        file_drawn(1, 3, true, in_view(460, 499), cx);
        let part_asked = asked_now(cx);
        assert_eq!(part_asked.start, 5_750);
        assert!(panels(cx).held[&1].navs[&3].paging.is_none());
        // The page's late reply: dropped.
        assert!(!came(panels(cx), asked, Some(page), part(500, 500..1_000, 9_000), None));
        assert!(panels(cx).held[&1].files[&3].asking, "still waits for the part gone to");
        assert!(came(panels(cx), part_asked, None, part(5_750, 5_750..6_250, 9_000), None));
        let (text, nav) = file_drawn(1, 3, true, in_view(250, 290), cx).unwrap();
        assert_eq!((text.start, text.lines.len(), nav.cursor), (5_750, 500, Some(6_000)));
        // A line within a part grown by scrolling stays in it.
        file_drawn(1, 3, true, in_view(460, 499), cx);
        let (asked, page) = paged_now(cx);
        assert!(came(panels(cx), asked, Some(page), part(6_250, 6_250..6_750, 9_000), None));
        file_drawn(1, 3, true, in_view(460, 499), cx);
        panels(cx).held.get_mut(&1).unwrap().go(3, Go { line: 6_500, reveal: true });
        let (text, nav) = file_drawn(1, 3, true, in_view(460, 499), cx).unwrap();
        assert_eq!((text.start, nav.want, nav.cursor, nav.go), (5_750, 5_750, Some(6_500), None));
        assert!(!panels(cx).held[&1].files[&3].asking, "nothing asked for it");
        // Near its end (not the file's): the part around it, so it can be
        // scrolled to its place.
        panels(cx).held.get_mut(&1).unwrap().go(3, Go { line: 6_700, reveal: false });
        file_drawn(1, 3, true, in_view(460, 499), cx);
        assert_eq!(asked_now(cx).start, 6_450);
        // A page in flight, and a line gone to in the part held: the draw
        // that goes there asks for no page (its rows are from before).
        holding(0, 500, 9_000, cx);
        file_drawn(1, 3, true, in_view(460, 499), cx);
        paged_now(cx);
        panels(cx).held.get_mut(&1).unwrap().go(3, Go { line: 10, reveal: false });
        let (_, nav) = file_drawn(1, 3, true, in_view(460, 499), cx).unwrap();
        assert_eq!((nav.cursor, nav.paging), (Some(10), None));
        assert!(!panels(cx).held[&1].files[&3].asking);
    });
}

#[gpui::test]
fn a_page_for_a_view_gone_or_replaced_is_dropped(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        // The file entry made again (it left the tree and came back).
        holding(0, 500, 9_000, cx);
        file_drawn(1, 3, true, in_view(460, 499), cx);
        let (asked, page) = paged_now(cx);
        let held = panels(cx).held.get_mut(&1).unwrap();
        held.files.remove(&3);
        held.navs.remove(&3);
        file_drawn(1, 3, true, in_view(460, 499), cx);
        assert!(!came(panels(cx), asked, Some(page), part(500, 500..1_000, 9_000), None));
        assert!(panels(cx).held[&1].files[&3].lines.is_empty());
        // A later connection.
        holding(0, 500, 9_000, cx);
        file_drawn(1, 3, true, in_view(460, 499), cx);
        let (asked, page) = paged_now(cx);
        panels(cx).held.get_mut(&1).unwrap().generation += 1;
        assert!(!came(panels(cx), asked, Some(page), part(500, 500..1_000, 9_000), None));
        assert_eq!(panels(cx).held[&1].files[&3].lines.len(), 500);
        // The view gone.
        holding(0, 500, 9_000, cx);
        file_drawn(1, 3, true, in_view(460, 499), cx);
        let (asked, page) = paged_now(cx);
        panels(cx).held.remove(&1);
        assert!(!came(panels(cx), asked, Some(page), part(500, 500..1_000, 9_000), None));
    });
}

#[gpui::test]
fn a_page_that_failed_isnt_asked_for_again_until_a_line_is_gone_to(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        holding(0, 500, 9_000, cx);
        file_drawn(1, 3, true, in_view(460, 499), cx);
        let (asked, page) = paged_now(cx);
        // Something else came: the lines held stay, and nothing more goes.
        assert!(came(panels(cx), asked, Some(page), part(700, 700..800, 9_000), None));
        let (text, _) = file_drawn(1, 3, true, in_view(460, 499), cx).unwrap();
        assert_eq!((text.lines.len(), text.error.is_none()), (500, true));
        assert!(!panels(cx).held[&1].files[&3].asking);
        // Said in the footer, and after a line gone to it pages again (not
        // on the draw that goes there).
        assert!(nav_of(cx).paging_stopped());
        panels(cx).held.get_mut(&1).unwrap().go(3, Go { line: 10, reveal: false });
        file_drawn(1, 3, true, in_view(460, 499), cx);
        assert!(!panels(cx).held[&1].files[&3].asking && !nav_of(cx).paging_stopped());
        file_drawn(1, 3, true, in_view(460, 499), cx);
        let (asked, page) = paged_now(cx);
        // Lost with the link: asked again on the next draw (a scroll), as if
        // it never went.
        assert!(!came(panels(cx), asked, Some(page), Fetched::NoLink, None));
        file_drawn(1, 3, true, in_view(460, 499), cx);
        assert!(panels(cx).held[&1].files[&3].asking);
        // Lines above that no longer reach the part: it's asked for afresh.
        holding(500, 500, 9_000, cx);
        file_drawn(1, 3, true, in_view(10, 50), cx);
        let (asked, page) = paged_now(cx);
        assert!(came(panels(cx), asked, Some(page), part(0, 0..300, 9_000), None));
        file_drawn(1, 3, true, in_view(10, 50), cx);
        let asked = asked_now(cx);
        assert_eq!((asked.start, asked.count), (500, 500));
    });
}

#[test]
fn colours_follow_their_lines_when_parts_join() {
    use crate::highlight::{Kind, Spans};
    let coloured = |n: usize| -> Option<Arc<[Spans]>> {
        Some((0..n).map(|i| vec![(0..i + 1, Kind::Keyword)]).collect())
    };
    let lines = |r: std::ops::Range<u64>| r.map(|i| format!("line {i}")).collect::<Vec<_>>();
    // A plain part, then a coloured one: the plain lines stay plain.
    let mut text = Text { lines: shared(lines(0..3)), total: 10, ..Text::default() };
    let shift = join_page(
        &mut text,
        Page { start: 3, count: 500, before: false },
        lines(3..5),
        coloured(2).as_deref(),
        10,
    );
    let colours = text.colours.as_deref().unwrap();
    assert_eq!((shift, text.lines.len(), colours.len()), (0, 5, 5));
    assert!(colours[2].is_empty());
    assert_eq!(colours[4], vec![(0..2, Kind::Keyword)]);
    // Lines before: added above, and the scroll moves by them.
    let mut text = Text { lines: shared(lines(5..8)), start: 5, total: 10, ..Text::default() };
    let shift =
        join_page(&mut text, Page { start: 3, count: 2, before: true }, lines(3..5), None, 10);
    assert_eq!((shift, text.start, text.colours.is_none()), (2, 3, true));
    assert_eq!(&*text.lines[0], "line 3");
}

fn nav_of(cx: &mut App) -> FileNav {
    panels(cx).held[&1].navs[&3].clone()
}

#[gpui::test]
fn replies_that_leave_the_view_near_an_end_ask_nothing_more_on_their_own(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        let still = |cx: &mut App| {
            for _ in 0..5 {
                file_drawn(1, 3, true, in_view(460, 499), cx);
            }
            assert!(!panels(cx).held[&1].files[&3].asking, "nothing more asked");
        };
        // An empty page below although the count says there's more: it
        // stops, the same count or a new one, and says so.
        for total in [9_000, 9_500] {
            holding(0, 500, 9_000, cx);
            file_drawn(1, 3, true, in_view(460, 499), cx);
            let (asked, page) = paged_now(cx);
            assert!(came(panels(cx), asked, Some(page), part(500, 0..0, total), None));
            still(cx);
            assert!(nav_of(cx).paging_stopped());
            // Even scrolled about.
            file_drawn(1, 3, true, in_view(459, 498), cx);
            assert!(!panels(cx).held[&1].files[&3].asking);
        }
        // A few lines below, still near the end: nothing more until the
        // view moves.
        holding(0, 500, 9_000, cx);
        file_drawn(1, 3, true, in_view(460, 499), cx);
        let (asked, page) = paged_now(cx);
        assert!(came(panels(cx), asked, Some(page), part(500, 500..503, 9_000), None));
        still(cx);
        // Lines above that came short of the part: it's asked for afresh
        // once, and short again, paging stops.
        holding(500, 500, 9_000, cx);
        let above = |cx: &mut App| {
            for _ in 0..5 {
                file_drawn(1, 3, true, in_view(10, 50), cx);
            }
        };
        above(cx);
        let (asked, page) = paged_now(cx);
        assert!(came(panels(cx), asked, Some(page), part(0, 0..300, 9_000), None));
        above(cx);
        let refresh = asked_now(cx);
        assert_eq!(refresh.start, 500);
        assert!(came(panels(cx), refresh, None, part(500, 500..1_000, 9_000), None));
        above(cx);
        assert!(!panels(cx).held[&1].files[&3].asking, "not while the view stays");
        file_drawn(1, 3, true, in_view(11, 51), cx);
        let (asked, page) = paged_now(cx);
        assert!(came(panels(cx), asked, Some(page), part(0, 0..300, 9_000), None));
        above(cx);
        file_drawn(1, 3, true, in_view(12, 52), cx);
        assert!(!panels(cx).held[&1].files[&3].asking && nav_of(cx).paging_stopped());
    });
}

#[gpui::test]
fn no_line_longer_than_a_computer_sends_is_kept(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let long = |n: usize, bytes: usize| -> Fetched {
            Fetched::Reply(Ok(Response::FileLines {
                start: 0,
                lines: vec!["x".repeat(bytes); n],
                total: 20_000,
                done: true,
                language: None,
            }))
        };
        // A part with a line one byte too long: something else.
        file_view_app(cx);
        file(1, 3, true, gpui::px(20.), cx);
        let asked = asked_now(cx);
        assert!(came(panels(cx), asked, None, long(500, MAX_LINE_BYTES + 1), None));
        let text = &panels(cx).held[&1].files[&3];
        assert!(text.error.is_some() && text.lines.is_empty());
        // Lines as long as can be, part after part: each taken, and what's
        // held stays within MAX_HELD of them.
        holding(0, 0, 20_000, cx);
        panels(cx)
            .held
            .get_mut(&1)
            .unwrap()
            .files
            .insert(3, Text { stale: true, ..Text::default() });
        file(1, 3, true, gpui::px(20.), cx);
        let asked = asked_now(cx);
        assert!(came(panels(cx), asked, None, long(500, MAX_LINE_BYTES), None));
        for step in 0..8 {
            let len = panels(cx).held[&1].files[&3].lines.len();
            file_drawn(1, 3, true, in_view(len - 40 - step, len - 1), cx);
            let (asked, page) = paged_now(cx);
            let reply = Fetched::Reply(Ok(Response::FileLines {
                start: page.start,
                lines: vec!["x".repeat(MAX_LINE_BYTES); 500],
                total: 20_000,
                done: true,
                language: None,
            }));
            assert!(came(panels(cx), asked, Some(page), reply, None));
            file_drawn(1, 3, true, in_view(0, 0), cx);
            let text = &panels(cx).held[&1].files[&3];
            let bytes: usize = text.lines.iter().map(|l| l.len()).sum();
            assert!(text.lines.len() <= MAX_HELD && bytes <= MAX_HELD * MAX_LINE_BYTES);
        }
        // A page with a line one byte too long: not kept, and paging stops.
        let len = panels(cx).held[&1].files[&3].lines.len();
        file_drawn(1, 3, true, in_view(len - 41, len - 1), cx);
        let (asked, page) = paged_now(cx);
        let reply = Fetched::Reply(Ok(Response::FileLines {
            start: page.start,
            lines: vec!["x".repeat(MAX_LINE_BYTES + 1); 2],
            total: 20_000,
            done: true,
            language: None,
        }));
        let before = panels(cx).held[&1].files[&3].start;
        came(panels(cx), asked, Some(page), reply, None);
        let text = &panels(cx).held[&1].files[&3];
        assert_eq!((text.start, text.lines.len()), (before, MAX_HELD));
        assert!(nav_of(cx).paging_stopped());
    });
}

/// The token of the read file 3 of view 1 waits for, if any.
fn read_of(cx: &mut App, view: u64) -> Option<u64> {
    panels(cx).held[&view].reads.get(&3).map(|(token, _)| *token)
}

#[gpui::test]
fn a_line_gone_to_drops_an_unanswered_page_and_paging_resumes_after(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        holding(0, 500, 9_000, cx);
        file_drawn(1, 3, true, in_view(460, 499), cx);
        let (page_asked, page) = paged_now(cx);
        assert_eq!(read_of(cx, 1), Some(page_asked.token));
        // Gone to again and again (the page never answered): one read at a
        // time, the one waited for; the page's was dropped with the first.
        for line in [10, 480, 6_000, 20, 7_000, 490] {
            panels(cx).held.get_mut(&1).unwrap().go(3, Go { line, reveal: false });
            for rows in [(460, 499), (461, 499)] {
                file_drawn(1, 3, true, in_view(rows.0, rows.1), cx);
            }
            let held = &panels(cx).held[&1];
            assert!(held.reads.len() <= 1);
            assert_eq!(read_of(cx, 1).unwrap_or(0), panels(cx).held[&1].files[&3].fetch);
        }
        // The page's late reply changes nothing; the part gone to comes,
        // and scrolling pages again.
        assert!(!came(panels(cx), page_asked, Some(page), part(500, 500..1_000, 9_000), None));
        let asked = asked_now(cx);
        // The part asked for before the last lines gone to comes; then the
        // one around the last (490), and scrolling pages again.
        assert_eq!(asked.start, 230);
        assert!(came(panels(cx), asked, None, part(230, 230..730, 9_000), None));
        file_drawn(1, 3, true, in_view(250, 290), cx);
        let asked = asked_now(cx);
        assert_eq!(asked.start, 240);
        assert!(came(panels(cx), asked, None, part(240, 240..740, 9_000), None));
        assert_eq!(read_of(cx, 1), None);
        file_drawn(1, 3, true, in_view(250, 290), cx);
        file_drawn(1, 3, true, in_view(460, 499), cx);
        assert_eq!(paged_now(cx).1, Page { start: 740, count: 500, before: false });
    });
}

#[gpui::test]
fn reads_go_with_the_file_the_connection_and_the_view(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let mut store = Panels::default();
        store.held.insert(1, held(S));
        cx.set_global(store);
        let mut touched = HashSet::new();
        let tree = |files: &[u32], cx: &mut App| {
            panels(cx).keep_views(S, vec![file_tree(1, files)], Vec::new(), &mut HashSet::new());
            for &file in files {
                file_drawn(1, file, true, in_view(0, 40), cx);
            }
        };
        let reads = |cx: &mut App| {
            let mut files: Vec<u32> = panels(cx).held[&1].reads.keys().copied().collect();
            files.sort_unstable();
            files
        };
        // Two files, a read each, none answered.
        tree(&[3, 4], cx);
        assert_eq!(reads(cx), [3, 4]);
        // The view switches files again and again: reads only for those it
        // shows now.
        for files in [&[4][..], &[5, 6], &[7], &[3, 8]] {
            tree(files, cx);
            assert_eq!(reads(cx), files);
        }
        // A later connection's tree: the old reads go (it asks afresh).
        let mut later = file_tree(1, &[3]);
        later.generation = 1;
        panels(cx).keep_views(S, vec![later], Vec::new(), &mut touched);
        assert!(reads(cx).is_empty());
        // The view goes: so do its reads; unmounted, everything does.
        tree(&[3], cx);
        let gone = mounts::Gone { view: 1, reason: "closed".into(), waiting: false };
        panels(cx).keep_gone(S, vec![gone], &mut touched);
        assert!(reads(cx).is_empty());
    });
}

#[gpui::test]
fn one_computer_has_a_bounded_number_of_reads_out(cx: &mut gpui::TestAppContext) {
    let views = 1..=(MAX_READS as u64 + 3);
    cx.update(|cx| {
        let mut store = Panels::default();
        for view in views.clone() {
            let mut held = held(S);
            held.shows = vec![3];
            store.held.insert(view, held);
        }
        // Another computer's view isn't counted with them.
        let mut other = held("fedcba9876543210");
        other.shows = vec![3];
        store.held.insert(99, other);
        cx.set_global(store);
        for view in views.clone().chain([99]) {
            file_drawn(view, 3, true, in_view(0, 40), cx);
        }
        let asking = |cx: &mut App| {
            panels(cx).held.values().filter(|h| h.server == S).map(|h| h.reads.len()).sum::<usize>()
        };
        assert_eq!(asking(cx), MAX_READS);
        assert!(read_of(cx, 99).is_some());
        // The three turned away wait to be woken; the other computer's
        // view wasn't turned away.
        let waiting = |cx: &mut App| {
            let mut views: Vec<u64> = panels(cx).denied.iter().copied().collect();
            views.sort_unstable();
            views
        };
        let denied: Vec<u64> = views.clone().filter(|v| read_of(cx, *v).is_none()).collect();
        assert_eq!((denied.len(), waiting(cx)), (3, denied.clone()));
        // A view with a read out goes (its read is cancelled): all three
        // turned away are woken by that alone; one gets the slot, the other
        // two are turned away again.
        let gone = mounts::Gone { view: 1, reason: "closed".into(), waiting: false };
        apply(S, Drained { gone: vec![gone], ..Drained::default() }, cx);
        assert_eq!(asking(cx), MAX_READS - 1);
        assert_eq!(waiting(cx), Vec::<u64>::new(), "room again: all of them woken");
        // Woken, it asks (as its redraw does).
        for &view in &denied {
            file_drawn(view, 3, true, in_view(0, 40), cx);
        }
        assert_eq!(asking(cx), MAX_READS);
        assert_eq!(waiting(cx).len(), 2, "full again: the rest wait");
    });
    // A read that comes back (lost: no link took it) wakes them too, with
    // no draw of theirs in between.
    cx.run_until_parked();
    cx.update(|cx| assert!(panels(cx).denied.is_empty()));
    // Their replies come (lost: no link took them), freeing the way.
    cx.run_until_parked();
    cx.update(|cx| {
        for view in views.clone() {
            file_drawn(view, 3, true, in_view(0, 40), cx);
        }
        let asked: Vec<bool> = views.clone().map(|v| read_of(cx, v).is_some()).collect();
        assert_eq!(asked.iter().filter(|a| **a).count(), MAX_READS);
    });
}

#[gpui::test]
fn a_view_at_its_held_edge_turned_away_pages_when_a_read_frees_up(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        // View 1 holds its first 500 lines of 9,000; as many other views of
        // the same computer as it allows each wait for a part.
        holding(0, 500, 9_000, cx);
        let others = 2..=(MAX_READS as u64 + 1);
        for view in others {
            let mut held = held(S);
            held.shows = vec![3];
            panels(cx).held.insert(view, held);
            file_drawn(view, 3, true, in_view(0, 40), cx);
        }
        // Scrolled to its last rows: no page while they're all out, and it
        // waits to be woken.
        for _ in 0..3 {
            file_drawn(1, 3, true, in_view(460, 499), cx);
            assert!(nav_of(cx).paging.is_none() && read_of(cx, 1).is_none());
            assert_eq!(panels(cx).denied.iter().copied().collect::<Vec<_>>(), [1]);
            // Nothing freed: not woken (no wake, redraw and wake again).
            assert!(wake_denied(cx).is_empty());
        }
        // Another view's read is cancelled (the view goes): woken by that
        // alone, and its next draw pages in the lines below.
        let gone = mounts::Gone { view: 2, reason: "closed".into(), waiting: false };
        apply(S, Drained { gone: vec![gone], ..Drained::default() }, cx);
        assert!(panels(cx).denied.is_empty(), "room again: woken");
        file_drawn(1, 3, true, in_view(460, 499), cx);
        let (asked, page) = paged_now(cx);
        assert_eq!((page.start, page.before), (500, false));
        assert_eq!(read_of(cx, 1), Some(asked.token));
    });
}

#[test]
fn coloured_lines_dropped_past_the_cap_take_their_colours() {
    use crate::highlight::{Kind, Spans};
    let colour = |i: usize| vec![(0..1 + i % 7, Kind::Keyword)];
    let held = MAX_HELD as u64;
    let mut text = Text {
        lines: (0..held).map(|i| SharedString::from(format!("line {i}"))).collect(),
        colours: Some((0..MAX_HELD).map(colour).collect()),
        total: 9_000,
        ..Text::default()
    };
    let more: Vec<String> = (held..held + 500).map(|i| format!("line {i}")).collect();
    let spans: Arc<[Spans]> = (MAX_HELD..MAX_HELD + 500).map(colour).collect();
    let page = Page { start: held, count: 500, before: false };
    let shift = join_page(&mut text, page, more, Some(&spans), 9_000);
    let colours = text.colours.as_deref().unwrap();
    assert_eq!(
        (shift, text.start, text.lines.len(), colours.len()),
        (-500, 500, MAX_HELD, MAX_HELD)
    );
    assert_eq!((&*text.lines[0], &colours[0]), ("line 500", &colour(500)));
    assert_eq!(colours[MAX_HELD - 1], colour(MAX_HELD + 499));
}

#[gpui::test]
fn the_last_line_of_a_file_is_scrolled_to_no_further_than_its_end(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        // Its last 500 of 2,000 lines, a view 40 rows of 20 px tall.
        holding(1_500, 500, 2_000, cx);
        file_drawn(1, 3, true, in_view(0, 39), cx);
        for reveal in [false, true] {
            panels(cx).held.get_mut(&1).unwrap().go(3, Go { line: 1_999, reveal });
            let (text, nav) = file_drawn(1, 3, true, in_view(0, 39), cx).unwrap();
            assert_eq!((text.start, nav.cursor), (1_500, Some(1_999)));
            // Its top at row 460 (as its layout will put it), not 496.
            assert_eq!(nav.scroll.unwrap().offset().y, gpui::px(-(460. * 20.)));
        }
    });
}

#[gpui::test]
fn a_match_in_view_stays_put_near_an_end_of_the_part_held(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        holding(0, 500, 9_000, cx);
        file_drawn(1, 3, true, in_view(420, 459), cx);
        let at = |cx: &mut App| nav_of(cx).scroll.unwrap().offset();
        let before = at(cx);
        // Found in view, 70 rows from the part's end: nothing asked or moved.
        panels(cx).held.get_mut(&1).unwrap().go(3, Go { line: 430, reveal: true });
        let (_, nav) = file_drawn(1, 3, true, in_view(420, 459), cx).unwrap();
        assert_eq!((nav.want, nav.cursor, at(cx)), (0, Some(430), before));
        assert!(!panels(cx).held[&1].files[&3].asking);
        // Gone to (not found), the same line: the part around it.
        panels(cx).held.get_mut(&1).unwrap().go(3, Go { line: 430, reveal: false });
        file_drawn(1, 3, true, in_view(420, 459), cx);
        assert_eq!(asked_now(cx).start, 180);
    });
}

/// A panel in a slot the computer ended as not offered (its parent had
/// stopped showing it) mounts again, as that view's mount, once the
/// parent's tree shows its slot again.
#[test]
fn a_slot_the_parents_tree_shows_again_mounts_again() {
    let mut desktop = Desktop::default();
    desktop.mounts.mount_as(1, MountSpec { show: "panel:p/main".into(), ..MountSpec::default() });
    let slot = Some(proto::SlotOf { parent: 1, id: "s".into() });
    desktop
        .mounts
        .mount_as(2, MountSpec { show: "panel:p/child".into(), slot, ..MountSpec::default() });
    welcomed(&mut desktop, vec![offer("p", "main")]);
    let tree = |rev, id: &str| {
        let kind = NodeKind::Slot {
            show: "panel:p/child".into(),
            id: id.into(),
            props: Some(String::new()),
        };
        Event::View { view: 1, rev, plugin: "p".into(), nodes: vec![node(kind, vec![])] }
    };
    let mut out = ExtOut::default();
    desktop.event(tree(1, "other"), &mut out);
    desktop.event(
        Event::ViewGone { view: 2, reason: "not shown".into(), not_offered: true },
        &mut out,
    );
    let mut out = ExtOut::default();
    desktop.event(tree(2, "s"), &mut out);
    let mounts: Vec<_> = (out.requests().iter())
        .filter_map(|(r, tag)| match r {
            Request::MountView { view, .. } => Some((*view, *tag)),
            _ => None,
        })
        .collect();
    assert_eq!(mounts, [(2, Some(2))]);
}

#[gpui::test]
fn a_swap_goes_only_to_the_layout_pane_its_view_is_drawn_in(cx: &mut gpui::TestAppContext) {
    use crate::plugins::screen::{Screen, ViewRecord};
    // Ids no view mounted here takes.
    const LAYOUT: u64 = 1 << 40;
    let app = crate::plugins::registry::tests::bare_app();
    let _ = cx;
    let handle = app.update(|cx| {
        let context =
            RemoteProps { project: Some("/srv/app".into()), thread: None, props: String::new() };
        let remote = RemoteRef::new(S, "hal.usage:overview", context);
        let qualified = remote.qualified();
        assert!(qualified.contains("#ctx="), "the pane keeps its context: {qualified}");
        // Mounted as the layout's pane-3 mounts it.
        let mut mount = Mount::top("pane", String::new());
        mount.reference.clone_from(&qualified);
        mount.parent = Some(LAYOUT);
        mount.slot = "pane-3".into();
        let view = cx.new(|cx| PluginView::new_remote(&remote, None, mount, cx));
        let handle = parse_scope(&view.read(cx).plugin).map(|(_, m)| m).expect("a scope key");
        let id = view.read(cx).id();
        let record = |id, parent, slot: &str, reference: &str| ViewRecord {
            id,
            plugin: "p".into(),
            surface: "s".into(),
            reference: reference.into(),
            props: "{}".into(),
            parent,
            slot: slot.into(),
        };
        let layout = record(LAYOUT, None, "layout", "");
        let set = |views: Vec<ViewRecord>, cx: &mut App| {
            cx.default_global::<Screen>().views = views;
        };
        // Held, but the last frame didn't draw it (off screen).
        set(vec![layout.clone()], cx);
        assert_eq!(pane_of(S, handle, cx), None);
        // Drawn straight in the layout's pane: that pane, as it keeps it.
        set(vec![layout.clone(), record(id, Some(LAYOUT), "pane-3", &qualified)], cx);
        assert_eq!(pane_of(S, handle, cx).as_deref(), Some(qualified.as_str()));
        // Another computer's view, or a view not held.
        assert_eq!(pane_of("fedcba9876543210", handle, cx), None);
        assert_eq!(pane_of(S, handle + 100, cx), None);
        // In another panel's slot, or in a window's.
        let panel = record(LAYOUT + 1, Some(LAYOUT), "pane-3", "panel:p/x");
        set(vec![layout.clone(), panel, record(id, Some(LAYOUT + 1), "pane-3", &qualified)], cx);
        assert_eq!(pane_of(S, handle, cx), None);
        let window = record(LAYOUT + 2, None, "modal", "panel:p/s");
        set(vec![window, record(id, Some(LAYOUT + 2), "pane-3", &qualified)], cx);
        assert_eq!(pane_of(S, handle, cx), None);
        // Drawn again in the pane, then the view goes.
        set(vec![layout, record(id, Some(LAYOUT), "pane-3", &qualified)], cx);
        drop(view);
        handle
    });
    app.update(|cx| assert_eq!(pane_of(S, handle, cx), None, "the view went"));
}
