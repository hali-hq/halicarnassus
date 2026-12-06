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
    });
}

/// An unknown computer's name starts a sentence with a capital; a
/// computer's own name is left as its user wrote it.
#[test]
fn an_unknown_computer_starts_a_sentence_capitalised() {
    assert_eq!(super::sentence_start("another computer"), "Another computer");
    assert_eq!(super::sentence_start("pi-box"), "pi-box");
}
