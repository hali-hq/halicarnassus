//! Remote views with a fake connection: trees and scenes as the phone gets
//! them, re-renders, a plugin that stops, forged actions, and effects routed
//! to the phone. Most tests supply the plugin's render results by hand
//! ([`Rendered`]). Launcher tests load the compatibility fixture to
//! exercise catalog publication and viewer resolution together.

use std::sync::Arc;

use super::*;
use crate::plugins::config::UiConfig;
use crate::remote::convert::Images;
use crate::remote::server::{Out, Outbox};
use crate::remote::{Conn, Remote};

/// An app with one full connection (1) and the views' global.
fn app() -> (gpui::TestAppContext, std::sync::mpsc::Receiver<Out>) {
    let app = gpui::TestAppContext::single();
    let (outbox, rx, _) = Outbox::detached();
    app.update(|cx| {
        cx.set_global(UiConfig::default());
        cx.set_global(registry::PluginRegistry::default());
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        let mut remote = Remote::new(tx);
        remote.conns.insert(
            1,
            Conn {
                via: super::super::server::Via::Lan,
                device: "d1".into(),
                mode: proto::Mode::Full,
                out: outbox,
                open: HashMap::new(),
                granted: Default::default(),
            },
        );
        cx.set_global(remote);
        init(cx);
    });
    (app, rx)
}

/// The messages queued for the connection, as JSON.
fn sent(rx: &std::sync::mpsc::Receiver<Out>) -> Vec<serde_json::Value> {
    rx.try_iter()
        .filter_map(|out| match out {
            Out::Message(json, _) => serde_json::from_str(&json).ok(),
            _ => None,
        })
        .collect()
}

fn view(plugin: &str) -> RemoteView {
    RemoteView {
        view_id: 900,
        plugin: plugin.into(),
        surface: "fence".into(),
        reference: format!("panel:{plugin}/fence"),
        props: "{}".into(),
        width: 360.,
        height: 0.,
        form_factor: t::FormFactor::Phone,
        events: false,
        project: None,
        thread: None,
        slot: None,
        pending: false,
        rendered: None,
        nodes: None,
        base: None,
        sent: None,
        rev: 0,
        inputs: HashMap::new(),
        inputs_changed: false,
        named: Named::default(),
        named_before: Named::default(),
        rows: HashMap::new(),
        rows_asked: 0,
        commands: None,
        keys: None,
        sliders: Vec::new(),
        base_images: Vec::new(),
        unoffered: Vec::new(),
        offered: HashMap::new(),
        offered_order: std::collections::VecDeque::new(),
        behaviours: None,
        focused: false,
        pinned: None,
        client_keys: std::sync::Arc::default(),
        told: HashSet::new(),
        scenes: Vec::new(),
        scene_versions: HashMap::new(),
        hotspots: HashMap::new(),
        actions: Actions::default(),
        previous: Actions::default(),
    }
}

fn node(kind: t::NodeKind, children: Vec<u32>, on: Vec<(t::EventKind, &str)>) -> t::Node {
    t::Node {
        kind,
        id: None,
        style: vec![],
        hover: vec![],
        children,
        on: on
            .into_iter()
            .map(|(event, action)| t::Handler { event, action: action.into() })
            .collect(),
        tooltip: None,
    }
}

/// A copy button and the scene `d`.
fn tree(copy: &str) -> Vec<t::Node> {
    vec![
        node(t::NodeKind::Icon("copy".into()), vec![], vec![(t::EventKind::Click, copy)]),
        node(t::NodeKind::Image("vector:d".into()), vec![], vec![]),
        node(t::NodeKind::Container, vec![0, 1], vec![]),
    ]
}

fn stored(version: u64, hotspot: &str) -> Arc<vector::Stored> {
    Arc::new(vector::Stored {
        version,
        scene: t::VectorScene {
            width: 10.,
            height: 10.,
            fit: t::VectorFit::Contain,
            shapes: vec![t::VectorShape::Hotspot(t::VectorHotspot {
                x: 0.,
                y: 0.,
                w: 1.,
                h: 1.,
                radius: 0.,
                action: hotspot.into(),
                tooltip: String::new(),
            })],
        },
    })
}

fn nodes(nodes: Vec<t::Node>) -> Rendered {
    Rendered::Nodes { nodes: Ok(nodes), rebuilt: false }
}

/// The JSON `apply` hands the outbox, read back.
fn read(messages: &[String]) -> Vec<ServerMessage> {
    messages.iter().map(|m| serde_json::from_str(m).unwrap()).collect()
}

fn kinds(messages: &[String]) -> Vec<&'static str> {
    read(messages)
        .iter()
        .map(|m| match m {
            ServerMessage::Event(proto::Event::Scene { .. }) => "scene",
            ServerMessage::Event(proto::Event::View { .. }) => "view",
            _ => "other",
        })
        .collect()
}

#[test]
fn trees_go_whole_when_they_change_with_their_scenes_first() {
    let mut images = Images::default();
    let mut v = view("hal.diagrams");
    let version = std::cell::Cell::new(1);
    let scene = |name: &str| (name == "d").then(|| stored(version.get(), "node:A"));

    let out = apply(&mut v, 7, nodes(tree("copy")), &scene, &mut images).unwrap();
    assert_eq!(kinds(&out), ["scene", "view"]);
    let out = read(&out);
    let ServerMessage::Event(proto::Event::View { view, rev, plugin, nodes: sent }) = &out[1]
    else {
        panic!()
    };
    assert_eq!((*view, *rev, plugin.as_str()), (7, 1, "hal.diagrams"));
    assert_eq!(sent[1].kind, wire::NodeKind::Vector("d".into()));
    assert!(v.actions.allows("copy") && v.actions.allows("node:A"));

    // Skipped (nothing it cares about changed), or the same nodes: nothing.
    assert!(apply(&mut v, 7, Rendered::Skipped, &scene, &mut images).unwrap().is_empty());
    assert!(apply(&mut v, 7, nodes(tree("copy")), &scene, &mut images).unwrap().is_empty());
    // A new build drawing the same: nothing for the phone either.
    let rebuilt = Rendered::Nodes { nodes: Ok(tree("copy")), rebuilt: true };
    assert!(apply(&mut v, 7, rebuilt, &scene, &mut images).unwrap().is_empty());

    // A new tree: rev 2; the old tree's actions still count, once.
    let out = apply(&mut v, 7, nodes(tree("copied")), &scene, &mut images).unwrap();
    assert_eq!(kinds(&out), ["view"]);
    assert!(matches!(&read(&out)[0], ServerMessage::Event(proto::Event::View { rev: 2, .. })));
    assert!(v.actions.allows("copied") && v.previous.allows("copy"));
    apply(&mut v, 7, nodes(tree("third")), &scene, &mut images).unwrap();
    assert!(!v.actions.allows("copy") && !v.previous.allows("copy"));

    // The scene's new version, between renders: the scene alone.
    version.set(2);
    let out = apply(&mut v, 7, Rendered::Skipped, &scene, &mut images).unwrap();
    assert_eq!(kinds(&out), ["scene"]);
}

#[test]
fn a_failing_broken_or_huge_view_is_gone() {
    let mut images = Images::default();
    let none = |_: &str| None;
    let mut v = view("p");
    let failed = Rendered::Nodes { nodes: Err("trap".into()), rebuilt: false };
    assert!(apply(&mut v, 1, failed, &none, &mut images).unwrap_err().contains("trap"));
    let cycle = vec![node(t::NodeKind::Container, vec![0], vec![])];
    assert!(apply(&mut v, 1, nodes(cycle), &none, &mut images).unwrap_err().contains("broken"));
    let huge = "x".repeat(proto::MAX_TREE_BYTES);
    let big = vec![node(t::NodeKind::Markdown(huge), vec![], vec![])];
    assert!(apply(&mut v, 1, nodes(big), &none, &mut images).is_err());
}

#[test]
fn a_view_whose_plugin_isnt_running_goes() {
    let (app, rx) = app();
    app.update(|cx| {
        cx.global_mut::<RemoteViews>().views.insert((1, 5), view("hal.gone"));
        refresh(cx);
        assert!(cx.global::<RemoteViews>().views.is_empty(), "forgotten");
    });
    let sent = sent(&rx);
    assert_eq!(sent[0]["event"], "view_gone");
    assert_eq!(sent[0]["view"], 5);
}

#[test]
fn the_epoch_moving_renders_the_phones_views_at_the_next_flush() {
    let (app, _rx) = app();
    // Observers hear of the epoch once the update that moved it is over.
    app.update(registry::bump_epoch);
    app.update(|cx| assert!(!cx.global::<Remote>().dirty.views, "no views, no work"));
    app.update(|cx| {
        cx.global_mut::<RemoteViews>().views.insert((1, 5), view("p"));
        registry::bump_epoch(cx);
    });
    app.update(|cx| {
        let dirty = &cx.global::<Remote>().dirty;
        assert!(dirty.views && dirty.armed);
    });
}

#[test]
fn only_actions_the_tree_offered_reach_the_plugin_and_only_on_its_connection() {
    let (app, _rx) = app();
    let mut images = Images::default();
    let mut v = view("p");
    apply(&mut v, 5, nodes(tree("copy")), &|_| None, &mut images).unwrap();
    app.update(|cx| {
        cx.global_mut::<RemoteViews>().views.insert((1, 5), v);
        assert_eq!(action(1, 5, "rm".into(), cx), Err("That action isn't in the view.".into()));
        assert_eq!(action(2, 5, "copy".into(), cx), Err("No such view.".into()));
        assert_eq!(action(1, 6, "copy".into(), cx), Err("No such view.".into()));
        // Offered: dispatched (to a plugin that isn't loaded here).
        assert_eq!(action(1, 5, "copy".into(), cx), Ok(()));
    });
}

#[test]
fn app_actions_are_refused_even_when_offered_by_the_tree() {
    let (app, _rx) = app();
    let mut images = Images::default();
    let mut v = view("p");
    apply(&mut v, 5, nodes(tree("app:expand-vector:d")), &|_| None, &mut images).unwrap();
    app.update(|cx| {
        cx.global_mut::<RemoteViews>().views.insert((1, 5), v);
        assert!(action(1, 5, "app:expand-vector:d".into(), cx).is_err());
        assert!(action(1, 5, "app:other".into(), cx).is_err());
    });
}

#[test]
fn a_phones_copy_reaches_the_phone_and_nothing_lands_on_the_macs_screen() {
    let (app, rx) = app();
    app.update(|cx| {
        cx.global_mut::<RemoteViews>().views.insert((1, 5), view("p"));
        let kept = phone_effects(
            "p",
            &RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 5 }, mount: None },
            vec![
                Effect::Copy("graph TD".into()),
                Effect::OpenModal("p/x".into(), "{}".into()),
                Effect::Open("thread:t".into(), t::Placement::Auto),
                Effect::OpenNavigate("thread:sidebar".into()),
                Effect::Open("panel:p/x".into(), t::Placement::Auto),
                Effect::RequestCapability(
                    crate::processes::grants::Grantee::Builtin("x".into()),
                    "threads".into(),
                ),
                Effect::FocusView(3),
                Effect::RequestRender,
                Effect::SetTimer(0, 2000, "uncopy".into()),
                // A launcher asking the window's layout to swap it.
                Effect::CallPlugin("hal.layouts".into(), "show-instead".into(), Vec::new()),
            ],
            cx,
        );
        let kept: Vec<String> = kept.iter().map(|e| format!("{e:?}")).collect();
        assert_eq!(kept.len(), 2, "{kept:?}");
        assert!(kept[0].starts_with("RequestRender") && kept[1].starts_with("SetTimer"));
    });
    let sent = sent(&rx);
    assert_eq!(
        sent,
        vec![
            serde_json::json!({"message": "event", "event": "copy_text", "text": "graph TD"}),
            serde_json::json!({"message": "event", "event": "open_thread", "thread": "t"}),
            serde_json::json!({"message": "event", "event": "open_thread", "thread": "sidebar"}),
        ],
        "a conversation opens on the phone; other references are dropped"
    );
}

#[test]
fn the_layout_is_out_of_a_remote_views_reach_however_it_is_spelled() {
    let (app, _rx) = app();
    app.update(|cx| {
        cx.global_mut::<registry::PluginRegistry>().entries.extend([
            registry::tests::entry("layouts", registry::Origin::Builtin, "hal.layouts"),
            registry::tests::entry("files", registry::Origin::Builtin, "hal.files"),
        ]);
        for spelling in ["hal.layouts", "layouts"] {
            assert!(super::layout_target(spelling, cx), "{spelling}");
        }
        assert!(!super::layout_target("files", cx));
        cx.global_mut::<RemoteViews>().views.insert((1, 5), view("p"));
        let kept = phone_effects(
            "p",
            &RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 5 }, mount: None },
            vec![
                Effect::CallPlugin("layouts".into(), "hand-over".into(), vec!["1".into()]),
                Effect::CallPlugin("layouts".into(), "show-instead".into(), Vec::new()),
            ],
            cx,
        );
        assert!(kept.is_empty(), "{kept:?}");
    });
}

#[test]
fn web_pages_a_phones_tap_opens_go_to_the_phone() {
    let (app, rx) = app();
    app.update(|cx| {
        cx.global_mut::<RemoteViews>().views.insert((1, 5), view("p"));
        let kept = phone_effects(
            "p",
            &RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 5 }, mount: None },
            vec![
                Effect::OpenUrl("https://github.com/o/r/pull/7".into()),
                Effect::Open("https://github.com/o/r/pull/8".into(), t::Placement::Auto),
                Effect::OpenInTab("HTTP://example.com/a".into()),
                Effect::OpenChoosing("http://example.com/b".into()),
                // Not a web page: dropped as before.
                Effect::OpenUrl("file:///etc/hosts".into()),
                Effect::Open("httpx://nope".into(), t::Placement::Auto),
            ],
            cx,
        );
        assert!(kept.is_empty(), "{kept:?}");
    });
    let opened: Vec<_> = sent(&rx).into_iter().filter(|m| m["event"] == "open_url").collect();
    assert_eq!(
        opened,
        vec![
            serde_json::json!({"message": "event", "event": "open_url", "url": "https://github.com/o/r/pull/7", "browser": true}),
            serde_json::json!({"message": "event", "event": "open_url", "url": "https://github.com/o/r/pull/8"}),
            serde_json::json!({"message": "event", "event": "open_url", "url": "HTTP://example.com/a"}),
            serde_json::json!({"message": "event", "event": "open_url", "url": "http://example.com/b"}),
        ],
        "`open-url` asks for the browser; `open` follows the phone's link offers"
    );
}

#[test]
fn plugins_list_only_their_own_phone_views_and_hear_when_they_go() {
    let (app, _rx) = app();
    app.update(|cx| {
        let entry = |id: u64, plugin: &str| t::ViewEntry {
            id,
            plugin: plugin.into(),
            surface: "prs".into(),
            reference: format!("panel:{plugin}/prs"),
            props: "{\"link\":\"x\"}".into(),
            parent: None,
            slot: PHONE_SLOT.into(),
        };
        let remote = cx.global_mut::<RemoteViews>();
        for (key, id, plugin) in
            [((1, 1), 10, "a"), ((1, 2), 11, "b"), ((2, 1), 12, "a"), ((2, 2), 13, "c")]
        {
            remote.views.insert(key, RemoteView { view_id: id, ..view(plugin) });
            remote.listed.insert(key, entry(id, plugin));
        }
        let ids = |plugin: &str, cx: &App| -> Vec<u64> {
            phone_views(plugin, cx).iter().map(|v| v.id).collect()
        };
        assert_eq!(ids("a", cx), [10, 12]);
        assert_eq!(ids("b", cx), [11]);
        assert_eq!(phone_views("a", cx)[0].props, "{\"link\":\"x\"}");
        unmount(1, 2, cx);
        assert!(ids("b", cx).is_empty());
        let unheard =
            |cx: &App| cx.global::<RemoteViews>().unheard.iter().cloned().collect::<Vec<_>>();
        assert_eq!(unheard(cx), ["b"], "only the plugin whose view went hears it");
        closed(2, cx);
        assert_eq!(ids("a", cx), [10]);
        // "c" never read its phone views: its view going wakes nobody.
        assert_eq!(unheard(cx), ["a", "b"]);
    });
    // Told (after the update that changed them), and the queue is empty again.
    app.update(|cx| assert!(cx.global::<RemoteViews>().unheard.is_empty()));
}

#[test]
fn a_view_that_fails_to_render_isnt_listed() {
    let (app, _rx) = app();
    app.update(|cx| {
        offer_panels(cx);
        // Offered, then gone at once: no plugin runs here.
        let m = Mount {
            props: "{\"link\":\"https://x.y/z\"}".into(),
            ..mounting("panel:me.tasks/tasks", Some("/other"))
        };
        super::mount(1, 1, m, cx).unwrap();
        assert!(phone_views("me.tasks", cx).is_empty());
    });
}

#[test]
fn closing_or_unmounting_forgets_views() {
    let (app, _rx) = app();
    app.update(|cx| {
        let views = &mut cx.global_mut::<RemoteViews>().views;
        views.insert((1, 1), view("p"));
        views.insert((1, 2), view("p"));
        views.insert((2, 1), view("p"));
        unmount(1, 2, cx);
        assert_eq!(cx.global::<RemoteViews>().views.len(), 2);
        closed(1, cx);
        let left: Vec<_> = cx.global::<RemoteViews>().views.keys().copied().collect();
        assert_eq!(left, [(2, 1)]);
    });
}

#[test]
fn mounting_refuses_what_it_cant_show() {
    let (app, _rx) = app();
    app.update(|cx| {
        let mount = |show: &str, handle: u64, cx: &mut App| {
            super::mount(1, handle, mounting(show, None), cx)
        };
        assert!(matches!(mount("nonsense", 1, cx), Err(Refused::Error(e)) if e.contains("isn't a reference")));
        // Nothing offers it (yet): the phone tries again on a new catalog.
        assert!(matches!(mount("panel:hal.nope/x", 1, cx), Err(Refused::NotOffered(_))));
        for handle in 0..proto::MAX_VIEWS as u64 {
            cx.global_mut::<RemoteViews>().views.insert((1, handle), view("p"));
        }
        let err = mount("panel:p/fence", 999, cx).unwrap_err();
        assert!(matches!(&err, Refused::Error(e) if e.contains("at once")), "{err:?}");
        let err = mount("panel:p/fence", 3, cx).unwrap_err();
        assert!(matches!(&err, Refused::Error(e) if e.contains("already")), "{err:?}");
    });
}

#[test]
fn icons_are_scenes_in_the_text_color() {
    let copy = icon("copy").expect("a built-in icon");
    assert_eq!((copy.width, copy.height), (24., 24.));
    assert!(!copy.shapes.is_empty());
    for shape in &copy.shapes {
        let wire::VectorShape::Path(path) = shape else { panic!("{shape:?}") };
        assert_eq!(path.paint.stroke, Some(wire::Color::Token("current".into())));
        assert_eq!(path.paint.stroke_width, 2.);
    }
    assert!(icon("no-such-icon").is_none());
    assert!(icon("../../etc/passwd").is_none());
}

#[test]
fn the_merged_worktree_icon_is_served() {
    // The branch icons phones draw for worktree statuses.
    for name in ["git-merge", "git-branch"] {
        let scene = icon(name).expect("a built-in icon");
        assert_eq!((scene.width, scene.height), (24., 24.));
        // Two circles and the lines between them.
        assert!(scene.shapes.len() >= 3, "{name}: {:?}", scene.shapes);
    }
}

#[test]
fn each_mounted_view_gets_the_scenes_it_names() {
    let mut images = Images::default();
    let scene = |name: &str| (name == "d").then(|| stored(1, "node:A"));
    let mut first = view("hal.diagrams");
    let out = apply(&mut first, 1, nodes(tree("copy")), &scene, &mut images).unwrap();
    assert_eq!(kinds(&out), ["scene", "view"]);
    // The same block mounted again (or twice) is a new view: the scene again.
    let mut again = view("hal.diagrams");
    let out = apply(&mut again, 2, nodes(tree("copy")), &scene, &mut images).unwrap();
    assert_eq!(kinds(&out), ["scene", "view"]);
}

fn mounting(show: &str, project: Option<&str>) -> Mount {
    Mount {
        show: show.into(),
        props: String::new(),
        size: (360., 0.),
        form_factor: proto::FormFactor::Phone,
        project: project.map(Into::into),
        thread: None,
        slot: None,
    }
}

/// The catalog offers Tasks everywhere and Checks in `/site`, Usage for
/// the app and Changes for a thread, and the phone was sent the projects
/// `/site` and `/other` and the thread `t-1`.
fn offer_panels(cx: &mut App) {
    let scoped = |plugin: &str, panel: &str, project: Option<&str>, scope| proto::PanelOffer {
        plugin: plugin.into(),
        panel: panel.into(),
        title: panel.into(),
        project: project.map(Into::into),
        scope,
        icon: None,
        extension_point: None,
        summary: None,
        order: None,
    };
    let offer = |plugin: &str, panel: &str, project: Option<&str>| {
        scoped(plugin, panel, project, proto::PanelScope::Project)
    };
    set_catalog(
        proto::Catalog {
            fences: vec![proto::FenceClaim {
                language: "mermaid".into(),
                plugin: "p".into(),
                panel: "fence".into(),
            }],
            panels: vec![
                offer("me.tasks", "tasks", None),
                offer("site.checks", "checks", Some("/site")),
                scoped("hal.usage", "usage", None, proto::PanelScope::App),
                scoped("hal.changes", "changes", None, proto::PanelScope::Thread),
            ],
            links: Vec::new(),
            viewers: Vec::new(),
            entries: Vec::new(),
        },
        proto::Catalog::default(),
        cx,
    );
    let project = |path: &str| proto::Project {
        path: path.into(),
        name: path.into(),
        icon: None,
        threads: Vec::new(),
        git: None,
        projectless: false,
    };
    let remote = cx.global_mut::<Remote>();
    remote.sent_projects = vec![project("/site"), project("/other")];
    remote.sent_threads.insert("t-1".into(), thread("t-1"));
}

fn thread(id: &str) -> proto::ThreadSummary {
    serde_json::from_value(serde_json::json!({
        "id": id, "project": "/site", "cwd": "/site", "status": "idle",
        "needs_input": false, "unseen": false, "updated_at": 1
    }))
    .expect("a summary")
}

#[test]
fn catalog_panels_mount_in_their_projects_only() {
    let (app, rx) = app();
    app.update(|cx| {
        offer_panels(cx);
        let mount = |show: &str, project: Option<&str>, handle: u64, cx: &mut App| {
            super::mount(1, handle, mounting(show, project), cx)
        };
        let hard = |r: Result<(), Refused>| match r {
            Err(Refused::Error(e)) => e,
            other => panic!("{other:?}"),
        };
        let later = |r: Result<(), Refused>| match r {
            Err(Refused::NotOffered(e)) => e,
            other => panic!("{other:?}"),
        };
        // A project the Mac never sent: refused outright.
        let err = hard(mount("panel:me.tasks/tasks", Some("/etc"), 1, cx));
        assert!(err.contains("no project"), "{err}");
        // A panel nobody offers (yet), with or without a project.
        let err = later(mount("panel:me.other/x", None, 1, cx));
        assert!(err.contains("isn't offered"), "{err}");
        // A code block's panel takes no project.
        later(mount("panel:p/fence", Some("/site"), 1, cx));
        later(mount("panel:me.other/x", Some("/site"), 1, cx));
        // A scoped project's panel: only in its own project.
        let err = hard(mount("panel:site.checks/checks", Some("/other"), 1, cx));
        assert!(err.contains("only for the project at /site"), "{err}");
        hard(mount("panel:site.checks/checks", None, 1, cx));
        // A project panel needs a project.
        let err = hard(mount("panel:me.tasks/tasks", None, 1, cx));
        assert!(err.contains("shown for a project"), "{err}");
        // Offered: mounted (and gone at once, since no plugin runs here).
        mount("panel:site.checks/checks", Some("/site"), 1, cx).unwrap();
        mount("panel:me.tasks/tasks", Some("/other"), 2, cx).unwrap();
    });
    let gone: Vec<_> = sent(&rx).into_iter().filter(|m| m["event"] == "view_gone").collect();
    assert_eq!(gone.len(), 2, "{gone:?}");
    assert!(gone[0]["reason"].as_str().unwrap().contains("site.checks"), "{gone:?}");
}

#[test]
fn app_and_thread_panels_mount_by_their_scope() {
    let (app, rx) = app();
    app.update(|cx| {
        offer_panels(cx);
        let mount = |show: &str, project: Option<&str>, thread: Option<&str>, cx: &mut App| {
            let m = Mount { thread: thread.map(Into::into), ..mounting(show, project) };
            super::mount(1, 1, m, cx)
        };
        let hard = |r: Result<(), Refused>| match r {
            Err(Refused::Error(e)) => e,
            other => panic!("{other:?}"),
        };
        // An app panel: with no project and no thread only.
        let err = hard(mount("panel:hal.usage/usage", Some("/site"), None, cx));
        assert!(err.contains("whole app's"), "{err}");
        hard(mount("panel:hal.usage/usage", None, Some("t-1"), cx));
        mount("panel:hal.usage/usage", None, None, cx).unwrap();
        // A thread panel: only with a thread the Mac sent.
        let err = hard(mount("panel:hal.changes/changes", Some("/site"), Some("t-9"), cx));
        assert!(err.contains("isn't on the remote computer any more"), "{err}");
        let err = hard(mount("panel:hal.changes/changes", Some("/site"), None, cx));
        assert!(err.contains("shown for a conversation"), "{err}");
        let err = hard(mount("panel:hal.changes/changes", Some("/other"), Some("t-1"), cx));
        assert!(err.contains("is in /site"), "not the thread's project: {err}");
        mount("panel:hal.changes/changes", Some("/site"), Some("t-1"), cx).unwrap();
        // Without a project, the thread's own is used.
        let m = Mount { thread: Some("t-1".into()), ..mounting("panel:hal.changes/changes", None) };
        super::mount(1, 2, m, cx).unwrap();
        // A project panel takes no thread.
        let err = hard(mount("panel:me.tasks/tasks", Some("/site"), Some("t-1"), cx));
        assert!(err.contains("takes no conversation"), "{err}");
    });
    let gone: Vec<_> = sent(&rx).into_iter().filter(|m| m["event"] == "view_gone").collect();
    assert_eq!(gone.len(), 3, "each mounted, then gone with no plugin running: {gone:?}");
    assert!(gone.iter().all(|g| g.get("not_offered").is_none()), "{gone:?}");
}

#[test]
fn the_phones_thread_is_the_views_thread() {
    let mut v = view("hal.changes");
    assert_eq!(v.info().thread, None);
    v.thread = Some("t-1".into());
    assert_eq!(v.info().thread.as_deref(), Some("t-1"));
}

#[test]
fn views_of_a_removed_thread_go() {
    let (app, rx) = app();
    app.update(|cx| {
        offer_panels(cx);
        let v = |thread: Option<&str>| RemoteView { thread: thread.map(Into::into), ..view("p") };
        let views = &mut cx.global_mut::<RemoteViews>().views;
        views.insert((1, 1), v(Some("t-1")));
        views.insert((1, 2), v(None));
        cx.global_mut::<Remote>().sent_threads.clear();
        threads_changed(cx);
        let left: Vec<_> = cx.global::<RemoteViews>().views.keys().copied().collect();
        assert_eq!(left, [(1, 2)]);
    });
    let sent = sent(&rx);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["view"], 1);
    assert!(sent[0].get("not_offered").is_none(), "for good: {sent:?}");
}

#[test]
fn the_phones_project_is_the_views_project() {
    let mut v = view("me.tasks");
    assert_eq!(v.info().project, None);
    v.project = Some("/site".into());
    let info = v.info();
    assert_eq!(info.project.as_deref(), Some("/site"));
    assert_eq!(info.form_factor, t::FormFactor::Phone);
}

#[test]
fn a_panel_the_catalog_stops_offering_goes() {
    let (app, rx) = app();
    app.update(|cx| {
        offer_panels(cx);
        let v = |reference: &str, project: Option<&str>| RemoteView {
            reference: reference.into(),
            project: project.map(Into::into),
            ..view("p")
        };
        let views = &mut cx.global_mut::<RemoteViews>().views;
        views.insert((1, 1), v("panel:me.tasks/tasks", Some("/other")));
        views.insert((1, 2), v("panel:site.checks/checks", Some("/site")));
        views.insert((1, 3), view("p"));
        // Checks loses its phone layout; Tasks and the fence's view stay.
        let mut catalog = cx.global::<RemoteViews>().catalog.clone();
        catalog.panels.retain(|p| p.plugin == "me.tasks");
        set_catalog(catalog.clone(), proto::Catalog::default(), cx);
        let left: Vec<_> = cx.global::<RemoteViews>().views.keys().copied().collect();
        assert_eq!(left, [(1, 1), (1, 3)]);
        // The fence's plugin stops: its code block's view goes too, to come
        // back when the plugin does.
        catalog.fences.clear();
        set_catalog(catalog, proto::Catalog::default(), cx);
        let left: Vec<_> = cx.global::<RemoteViews>().views.keys().copied().collect();
        assert_eq!(left, [(1, 1)]);
    });
    let sent = sent(&rx);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(
        (sent[1]["view"].as_u64(), &sent[1]["not_offered"]),
        (Some(3), &serde_json::json!(true))
    );
    assert_eq!((sent[0]["event"].as_str(), sent[0]["view"].as_u64()), (Some("view_gone"), Some(2)));
    assert_eq!(sent[0]["not_offered"], true, "mounted again if offered later");
}

#[test]
fn views_of_a_removed_project_go() {
    let (app, rx) = app();
    app.update(|cx| {
        offer_panels(cx);
        let v =
            |project: Option<&str>| RemoteView { project: project.map(Into::into), ..view("p") };
        let views = &mut cx.global_mut::<RemoteViews>().views;
        views.insert((1, 1), v(Some("/other")));
        views.insert((1, 2), v(Some("/site")));
        views.insert((1, 3), v(None));
        cx.global_mut::<Remote>().sent_projects.retain(|p| p.path == "/site");
        projects_changed(cx);
        let left: Vec<_> = cx.global::<RemoteViews>().views.keys().copied().collect();
        assert_eq!(left, [(1, 2), (1, 3)]);
    });
    let sent = sent(&rx);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["view"], 1);
    assert!(sent[0].get("not_offered").is_none(), "for good: {sent:?}");
}

#[test]
fn phone_views_count_as_live_for_host_data_watchers() {
    let (app, _rx) = app();
    app.update(|cx| {
        assert!(!crate::plugins::usage_cache::live_views(cx).contains(&900));
        cx.global_mut::<RemoteViews>().views.insert((1, 1), view("hal.usage"));
        let live = crate::plugins::usage_cache::live_views(cx);
        assert!(live.contains(&900), "a phone's view of a usage overview: {live:?}");
    });
}

/// A filter input, a list of `keys`, a terminal and a file.
fn panel(keys: &[&str]) -> Vec<t::Node> {
    let input = t::InputSpec {
        id: "filter".into(),
        placeholder: "Filter".into(),
        intercept: vec!["enter".into()],
        max_lines: 1,
    };
    let list = t::ListSpec {
        id: "issues".into(),
        items: keys.iter().map(|k| (*k).to_owned()).collect(),
        follow_tail: false,
    };
    vec![
        node(t::NodeKind::TextInput(input), vec![], vec![]),
        node(t::NodeKind::List(list), vec![], vec![]),
        node(
            t::NodeKind::Terminal(t::TerminalSpec { process: "sh".into(), font_size: None }),
            vec![],
            vec![],
        ),
        node(
            t::NodeKind::FileView(t::FileViewSpec { file: 3, line_numbers: true, font_size: None }),
            vec![],
            vec![],
        ),
        node(t::NodeKind::Container, vec![0, 1, 2, 3], vec![]),
    ]
}

#[test]
fn inputs_hold_the_phones_text_per_view_and_say_which_edit_they_have() {
    let (app, rx) = app();
    let mut images = Images::default();
    let mut v = view("p");
    apply(&mut v, 5, nodes(panel(&["a"])), &|_| None, &mut images).unwrap();
    let wire::NodeKind::TextInput { value, edit, .. } = &v.sent.as_ref().unwrap()[0].kind else {
        panic!()
    };
    assert_eq!((value.as_deref(), *edit), (Some(""), 0), "a newer Mac's input takes edits");
    app.update(|cx| {
        cx.global_mut::<RemoteViews>().views.insert((1, 5), v);
        let edit = |id: &str, text: &str, seq, event| Input {
            id: id.into(),
            text: text.into(),
            cursor: 99,
            seq,
            reset: 0,
            event,
        };
        let changed = wire::InputEvent::Changed;
        assert!(input(1, 5, edit("nope", "x", 1, changed), cx).is_err(), "not in the tree");
        assert!(input(1, 5, edit("filter", "x", 1, wire::InputEvent::Unknown), cx).is_err());
        assert_eq!(input(1, 5, edit("filter", "bug", 2, changed), cx), Ok(()));
        // An older edit arriving late changes nothing.
        assert_eq!(input(1, 5, edit("filter", "bu", 1, changed), cx), Ok(()));
        // Focus carries no text.
        assert_eq!(input(1, 5, edit("filter", "", 3, wire::InputEvent::Focus), cx), Ok(()));
        let v = cx.global_mut::<RemoteViews>().views.get_mut(&(1, 5)).unwrap();
        assert_eq!(v.inputs["filter"], PhoneInput { text: "bug".into(), edit: 2, reset: 0 });
        // Sent again with the next flush, though the plugin drew nothing new.
        let mut images = Images::default();
        let messages = apply(v, 5, Rendered::Skipped, &|_| None, &mut images).unwrap();
        assert_eq!(messages.len(), 1);
    });
    let _ = sent(&rx);
    app.update(|cx| {
        // The plugin clears it while handling the phone's submit.
        let origin = RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 5 }, mount: None };
        let kept = phone_effects(
            "p",
            &origin,
            vec![
                Effect::SetInputText("filter".into(), "fix".into()),
                Effect::ReplaceInputRange("filter".into(), 0, 1, "F".into()),
                Effect::SetInputChips("filter".into(), vec![]),
                Effect::FocusInput("filter".into()),
            ],
            cx,
        );
        assert!(kept.is_empty(), "none of them reach the Mac's input: {kept:?}");
        let v = cx.global_mut::<RemoteViews>().views.get_mut(&(1, 5)).unwrap();
        assert_eq!(v.inputs["filter"], PhoneInput { text: "Fix".into(), edit: 2, reset: 2 });
        let mut images = Images::default();
        let messages = apply(v, 5, Rendered::Skipped, &|_| None, &mut images).unwrap();
        // An edit the phone made before it saw that doesn't undo it.
        let late = Input {
            id: "filter".into(),
            text: "fix it".into(),
            cursor: 6,
            seq: 3,
            reset: 0,
            event: wire::InputEvent::Changed,
        };
        assert_eq!(input(1, 5, late, cx), Ok(()));
        let v = cx.global::<RemoteViews>().views.get(&(1, 5)).unwrap();
        assert_eq!(v.inputs["filter"].text, "Fix");
        let tree: serde_json::Value = serde_json::from_str(&messages[0]).unwrap();
        assert_eq!(
            tree["nodes"][0]["kind"]["v"],
            serde_json::json!({"id": "filter", "placeholder": "Filter", "max_lines": 1,
                               "value": "Fix", "edit": 2, "reset": 2})
        );
    });
}

#[test]
fn rows_come_on_request_for_keys_the_list_has() {
    let (app, rx) = app();
    let mut images = Images::default();
    let mut v = view("p");
    apply(&mut v, 5, nodes(panel(&["a@1", "b@1"])), &|_| None, &mut images).unwrap();
    app.update(|cx| {
        cx.global_mut::<RemoteViews>().views.insert((1, 5), v);
        assert!(list_rows(1, 5, "other", vec!["a@1".into()], cx).is_err());
        // The plugin isn't loaded here: its rows come without nodes, and the
        // view stays.
        let asked = vec!["b@1".into(), "zzz".into(), "a@1".into(), "a@1".into()];
        assert_eq!(list_rows(1, 5, "issues", asked, cx), Ok(()));
        assert!(cx.global::<RemoteViews>().views.contains_key(&(1, 5)));
    });
    let sent = sent(&rx);
    assert_eq!(
        sent,
        vec![serde_json::json!({"message": "event", "event": "list_rows", "view": 5,
            "list": "issues", "rows": [{"key": "a@1", "nodes": []}, {"key": "b@1", "nodes": []}]})]
    );
    // A tree whose list dropped a key forgets its row (after the next).
    app.update(|cx| {
        let v = cx.global_mut::<RemoteViews>().views.get_mut(&(1, 5)).unwrap();
        let mut images = Images::default();
        apply(v, 5, nodes(panel(&["b@1"])), &|_| None, &mut images).unwrap();
        assert_eq!(v.rows["issues"].len(), 2, "the tree before still had it");
        apply(v, 5, nodes(panel(&["b@1", "c@1"])), &|_| None, &mut images).unwrap();
        let keys: Vec<&String> = v.rows["issues"].keys().collect();
        assert_eq!(keys, ["b@1"]);
    });
}

#[test]
fn a_rows_actions_may_be_fired() {
    let (app, _rx) = app();
    let mut v = view("p");
    let mut images = Images::default();
    apply(&mut v, 5, nodes(panel(&["a"])), &|_| None, &mut images).unwrap();
    let mut row = SentRow::default();
    let mut button = wire::ViewNode::new(wire::NodeKind::Container);
    button.on = vec![wire::Handler { event: wire::EventKind::Click, action: "open:a".into() }];
    row.actions = Actions::of(&[button], []);
    v.rows.entry("issues".into()).or_default().insert("a".into(), row);
    app.update(|cx| {
        cx.global_mut::<RemoteViews>().views.insert((1, 5), v);
        assert_eq!(action(1, 5, "open:a".into(), cx), Ok(()));
        assert!(action(1, 5, "open:b".into(), cx).is_err());
    });
}

#[test]
fn terminals_files_and_commands_are_only_the_views() {
    let (app, rx) = app();
    let mut images = Images::default();
    let mut v = view("p");
    apply(&mut v, 5, nodes(panel(&[])), &|_| None, &mut images).unwrap();
    let sent_nodes = v.sent.clone().unwrap();
    assert_eq!(sent_nodes[2].kind, wire::NodeKind::TerminalText { process: "sh".into() });
    assert_eq!(sent_nodes[3].kind, wire::NodeKind::FileText { file: 3, line_numbers: true });
    v.commands = Some(vec![wire::ViewCommand {
        name: "new".into(),
        title: "New".into(),
        on: None,
        keys: vec![],
    }]);
    app.update(|cx| {
        cx.global_mut::<RemoteViews>().views.insert((1, 5), v);
        assert_eq!(terminal(1, 5, "sh", cx), Ok("p".to_owned()));
        assert!(terminal(1, 5, "other", cx).is_err());
        assert_eq!(file(1, 5, 3, cx), Ok("p".to_owned()));
        assert!(file(1, 5, 4, cx).is_err());
        assert!(run_command(1, 5, "delete-everything".into(), cx).is_err());
        assert_eq!(run_command(1, 5, "new".into(), cx), Ok(()));
        // New output is told once, until the phone asks for the screen.
        process_output("p", "sh", cx);
        process_output("p", "sh", cx);
        process_output("p", "other", cx);
        process_output("q", "sh", cx);
    });
    let told: Vec<_> = sent(&rx).into_iter().filter(|m| m["event"] == "terminal_output").collect();
    assert_eq!(
        told,
        [serde_json::json!({"message": "event", "event": "terminal_output",
        "view": 5, "process": "sh"})]
    );
    app.update(|cx| {
        terminal(1, 5, "sh", cx).unwrap();
        process_output("p", "sh", cx);
    });
    assert_eq!(sent(&rx).len(), 1, "told again once asked");
}

#[test]
fn replacing_a_range_stays_on_character_boundaries() {
    assert_eq!(replace_range("héllo", 1, 3, "e"), "hello");
    // Inside the é: the end moves back to its start.
    assert_eq!(replace_range("héllo", 1, 2, "e"), "heéllo");
    assert_eq!(replace_range("abc", 5, 1, "X"), "aX");
    assert_eq!(replace_range("", 0, 0, "x"), "x");
}

// ---------------------------------------------------------------------------
// Panels in slots

/// A view of `plugin`'s `surface`, in `slot` of view `parent` when given,
/// whose tree shows `slots` (id, reference, props).
fn slotted(
    plugin: &str,
    surface: &str,
    parent: Option<(u64, &str)>,
    slots: &[(&str, &str, &str)],
) -> RemoteView {
    let mut named = Named::default();
    for (id, show, props) in slots {
        named.slots.push(((*id).into(), (*show).into(), (*props).into()));
    }
    RemoteView {
        surface: surface.into(),
        reference: format!("panel:{plugin}/{surface}"),
        props: String::new(),
        project: Some("/site".into()),
        thread: Some("t-1".into()),
        slot: parent.map(|(parent, id)| proto::SlotOf { parent, id: id.into() }),
        named,
        ..view(plugin)
    }
}

fn into_slot(show: &str, props: &str, parent: u64, id: &str) -> Mount {
    Mount {
        props: props.into(),
        slot: Some(proto::SlotOf { parent, id: id.into() }),
        ..mounting(show, None)
    }
}

/// Mount `m` as view 99 of connection 1: why it's refused. No plugin runs
/// in tests, so one the parent does show is refused last, for that.
fn refused(m: Mount, cx: &mut App) -> Refused {
    cx.global_mut::<registry::PluginRegistry>().ready = true;
    super::mount(1, 99, m, cx).expect_err("no plugin runs")
}

#[test]
fn a_slot_mount_is_refused_unless_the_parent_shows_it() {
    let (app, _rx) = app();
    app.update(|cx| {
        // No parent (yet): mounted again once it's back.
        let m = into_slot("panel:a.card/card", "", 1, "usage");
        assert!(matches!(refused(m, cx), Refused::NotOffered(_)));
        let slots = [("usage", "panel:a.card/card", "{\"compact\":true}")];
        let outer = slotted("a.outer", "outer", None, &slots);
        cx.global_mut::<RemoteViews>().views.insert((1, 1), outer);
        for (show, props, id) in [
            ("panel:a.card/card", "{\"compact\":true}", "other"),
            ("panel:a.card/card", "{}", "usage"),
            ("panel:a.other/card", "{\"compact\":true}", "usage"),
        ] {
            let err = refused(into_slot(show, props, 1, id), cx);
            assert!(matches!(&err, Refused::Error(e) if e.contains("no slot")), "{err:?}");
        }
        // What the tree shows gets as far as looking the panel up (by the
        // parent's project), without the catalog offering it.
        let err = refused(into_slot("panel:a.card/card", "{\"compact\":true}", 1, "usage"), cx);
        assert_eq!(err, Refused::Error("No panel “a.card/card” here.".into()));
    });
}

#[test]
fn a_panel_cant_show_inside_itself() {
    let (app, _rx) = app();
    app.update(|cx| {
        let outer = slotted("a.outer", "outer", None, &[("self", "panel:a.outer/outer", "")]);
        cx.global_mut::<RemoteViews>().views.insert((1, 1), outer);
        let err = refused(into_slot("panel:a.outer/outer", "", 1, "self"), cx);
        assert!(matches!(&err, Refused::Error(e) if e.contains("inside itself")), "{err:?}");
        // Nor around its parent: no cycle through a grandparent either.
        let card =
            slotted("a.card", "card", Some((1, "usage")), &[("x", "panel:a.outer/outer", "")]);
        cx.global_mut::<RemoteViews>().views.insert((1, 2), card);
        let err = refused(into_slot("panel:a.outer/outer", "", 2, "x"), cx);
        assert!(matches!(&err, Refused::Error(e) if e.contains("inside itself")), "{err:?}");
    });
}

#[test]
fn slots_nest_only_so_deep_and_count_against_the_views_limit() {
    let (app, _rx) = app();
    app.update(|cx| {
        // A chain of views, each showing the next in a slot.
        let deep = proto::MAX_SLOT_DEPTH as u64;
        for handle in 1..=deep + 1 {
            let parent = (handle > 1).then_some((handle - 1, "next"));
            let v = slotted("chain", &format!("s{handle}"), parent, &[("next", "panel:a/b", "")]);
            cx.global_mut::<RemoteViews>().views.insert((1, handle), v);
        }
        // As deep as slots go: as far as looking the panel up.
        let err = refused(into_slot("panel:a/b", "", deep, "next"), cx);
        assert!(matches!(&err, Refused::Error(e) if e.contains("No panel")), "{err:?}");
        let err = refused(into_slot("panel:a/b", "", deep + 1, "next"), cx);
        assert!(matches!(&err, Refused::Error(e) if e.contains("deep")), "{err:?}");
        // The views in slots are views: the 64 count them.
        for handle in 100..100 + proto::MAX_VIEWS as u64 {
            cx.global_mut::<RemoteViews>().views.insert((1, handle), view("p"));
        }
        let err = refused(into_slot("panel:a/b", "", deep, "next"), cx);
        assert!(matches!(&err, Refused::Error(e) if e.contains("at once")), "{err:?}");
    });
}

#[test]
fn panels_in_slots_go_with_their_parent() {
    let (app, rx) = app();
    app.update(|cx| {
        let views = &mut cx.global_mut::<RemoteViews>().views;
        views.insert((1, 1), slotted("a.outer", "outer", None, &[]));
        views.insert((1, 2), slotted("a.card", "card", Some((1, "usage")), &[]));
        views.insert((1, 3), slotted("a.inner", "inner", Some((2, "x")), &[]));
        views.insert((1, 4), view("p"));
        // The same handle on another connection isn't its child.
        views.insert((2, 5), slotted("a.card", "card", Some((1, "usage")), &[]));
        // The phone unmounting the parent forgets its slots' views: no news.
        unmount(1, 1, cx);
        let left: Vec<_> = cx.global::<RemoteViews>().views.keys().copied().collect();
        assert_eq!(left, [(1, 4), (2, 5)]);
    });
    assert!(sent(&rx).is_empty());
}

#[test]
fn panels_in_slots_wait_with_their_parent_and_arent_in_the_catalog() {
    let (app, rx) = app();
    app.update(|cx| {
        offer_panels(cx);
        let tasks = RemoteView {
            reference: "panel:me.tasks/tasks".into(),
            project: Some("/site".into()),
            ..view("me.tasks")
        };
        let views = &mut cx.global_mut::<RemoteViews>().views;
        views.insert((1, 1), tasks);
        views.insert((1, 2), slotted("a.card", "card", Some((1, "usage")), &[]));
        // The card isn't offered on its own: it stays with its parent.
        let mut catalog = cx.global::<RemoteViews>().catalog.clone();
        set_catalog(catalog.clone(), proto::Catalog::default(), cx);
        assert_eq!(cx.global::<RemoteViews>().views.len(), 2);
        catalog.panels.retain(|p| p.plugin != "me.tasks");
        set_catalog(catalog, proto::Catalog::default(), cx);
        assert!(cx.global::<RemoteViews>().views.is_empty());
    });
    let sent = sent(&rx);
    let gone: Vec<_> =
        sent.iter().map(|m| (m["view"].as_u64(), m["not_offered"].as_bool())).collect();
    assert_eq!(gone, [(Some(1), Some(true)), (Some(2), Some(true))], "both mount again: {sent:?}");
}

#[test]
fn a_panel_its_parents_trees_stop_showing_goes() {
    let (app, rx) = app();
    app.update(|cx| {
        let shows = [("usage", "panel:a.card/card", "")];
        let mut outer = slotted("a.outer", "outer", None, &[]);
        outer.named_before = slotted("a.outer", "outer", None, &shows).named;
        let views = &mut cx.global_mut::<RemoteViews>().views;
        views.insert((1, 1), outer);
        views.insert((1, 2), slotted("a.card", "card", Some((1, "usage")), &[]));
        views.insert((1, 3), slotted("a.card", "card", Some((1, "gone")), &[]));
        prune_children((1, 1), cx);
        // The tree before still showed `usage`: a phone's mount may cross it.
        let left: Vec<_> = cx.global::<RemoteViews>().views.keys().copied().collect();
        assert_eq!(left, [(1, 1), (1, 2)]);
    });
    let sent = sent(&rx);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!((sent[0]["view"].as_u64(), sent[0].get("not_offered")), (Some(3), None));
}

#[test]
fn a_phone_cant_mount_a_view_as_the_macs() {
    let (app, _rx) = app();
    app.update(|cx| {
        offer_panels(cx);
        let m = Mount {
            form_factor: proto::FormFactor::Desktop,
            ..mounting("panel:me.tasks/tasks", Some("/site"))
        };
        let err = super::mount(1, 1, m, cx).unwrap_err();
        assert!(
            matches!(&err, Refused::Error(e) if e.contains("as the host computer's")),
            "{err:?}"
        );
        let slots = [("usage", "panel:a.card/card", "")];
        let outer = slotted("a.outer", "outer", None, &slots);
        cx.global_mut::<RemoteViews>().views.insert((1, 1), outer);
        let m = Mount {
            form_factor: proto::FormFactor::Desktop,
            ..into_slot("panel:a.card/card", "", 1, "usage")
        };
        let err = super::mount(1, 2, m, cx).unwrap_err();
        assert!(
            matches!(&err, Refused::Error(e) if e.contains("as the host computer's")),
            "{err:?}"
        );
    });
}

#[test]
fn before_the_plugins_load_a_slot_waits_as_its_parent_is_shown() {
    let (app, rx) = app();
    app.update(|cx| {
        let slots = [("usage", "panel:a.card/card", "")];
        let outer = RemoteView {
            form_factor: t::FormFactor::Tablet,
            ..slotted("a.outer", "outer", None, &slots)
        };
        cx.global_mut::<RemoteViews>().views.insert((1, 1), outer);
        // Not loaded yet (a restart in place): taken, drawn later. The
        // phone said phone; its parent is on a tablet.
        assert_eq!(super::mount(1, 2, into_slot("panel:a.card/card", "", 1, "usage"), cx), Ok(()));
        let child = &cx.global::<RemoteViews>().views[&(1, 2)];
        assert!(child.pending);
        assert_eq!(child.form_factor, t::FormFactor::Tablet);
        assert_eq!(child.project.as_deref(), Some("/site"));
        // Still loading: nothing to send, and it stays.
        refresh_view((1, 2), cx);
        assert!(cx.global::<RemoteViews>().views.contains_key(&(1, 2)));
        // Loaded, without that panel: it goes, saying why.
        cx.global_mut::<registry::PluginRegistry>().ready = true;
        refresh_view((1, 2), cx);
        assert!(!cx.global::<RemoteViews>().views.contains_key(&(1, 2)));
    });
    let sent = sent(&rx);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["view"], 2);
    assert!(sent[0]["reason"].as_str().is_some_and(|r| r.contains("No panel")), "{sent:?}");
}

#[test]
fn a_slot_in_a_row_it_was_sent_may_mount() {
    let (app, _rx) = app();
    app.update(|cx| {
        let mut outer = slotted("a.outer", "outer", None, &[]);
        let row = SentRow {
            slots: vec![("row-card".into(), "panel:a.card/card".into(), String::new())],
            ..SentRow::default()
        };
        outer.rows.entry("issues".into()).or_default().insert("k1".into(), row);
        cx.global_mut::<RemoteViews>().views.insert((1, 1), outer);
        // As far as looking the panel up: the row's slot was found.
        let err = refused(into_slot("panel:a.card/card", "", 1, "row-card"), cx);
        assert!(matches!(&err, Refused::Error(e) if e.contains("No panel")), "{err:?}");
        // And it isn't pruned while the row is held.
        let card = slotted("a.card", "card", Some((1, "row-card")), &[]);
        cx.global_mut::<RemoteViews>().views.insert((1, 2), card);
        prune_children((1, 1), cx);
        assert!(cx.global::<RemoteViews>().views.contains_key(&(1, 2)));
    });
}

#[test]
fn a_parent_that_fails_takes_its_slots_views_with_it() {
    let (app, rx) = app();
    app.update(|cx| {
        // Its plugin isn't running, so its render fails.
        let views = &mut cx.global_mut::<RemoteViews>().views;
        views.insert((1, 1), slotted("a.outer", "outer", None, &[]));
        views.insert((1, 2), slotted("a.card", "card", Some((1, "usage")), &[]));
        views.insert((1, 3), slotted("a.inner", "inner", Some((2, "x")), &[]));
        refresh_view((1, 1), cx);
        assert!(cx.global::<RemoteViews>().views.is_empty());
    });
    let sent = sent(&rx);
    let gone: Vec<_> =
        sent.iter().map(|m| (m["view"].as_u64(), m.get("not_offered").is_some())).collect();
    assert_eq!(gone, [(Some(2), false), (Some(3), false), (Some(1), false)], "{sent:?}");
}

// ---- Desktop views for a paired computer (T-tekg) ---------------------------------------

/// Connection `conn` of a device paired as a computer, on the app's
/// remote: granted `DesktopViews` if `desktop` (an older client doesn't ask
/// for it). The device is made in memory only, with an id of its own. Its
/// outbox's messages, and the device's id.
fn computer(conn: u64, desktop: bool, cx: &mut App) -> (std::sync::mpsc::Receiver<Out>, String) {
    let device = {
        let mut devices = super::super::SHARED.devices.peek();
        let devices = devices.get_or_insert_with(Default::default);
        devices.add("Mac", 1, crate::remote::devices::Kind::Computer).id
    };
    let (outbox, rx, _) = Outbox::detached();
    let mut granted = crate::remote::rich::Granted::of(&[proto::Feature::Computer]);
    granted.desktop = desktop;
    cx.global_mut::<Remote>().conns.insert(
        conn,
        Conn {
            via: super::super::server::Via::Lan,
            device: device.clone(),
            mode: proto::Mode::Full,
            out: outbox,
            open: HashMap::new(),
            granted,
        },
    );
    (rx, device)
}

/// A computer catalog offering Files in the picker, Background in the
/// drawer (with its summary) and a scoped project's Checks in `/site`.
fn computer_offers() -> proto::Catalog {
    let offer = |plugin: &str, panel: &str, project: Option<&str>| proto::PanelOffer {
        plugin: plugin.into(),
        panel: panel.into(),
        title: panel.into(),
        project: project.map(Into::into),
        scope: proto::PanelScope::Project,
        icon: None,
        extension_point: None,
        summary: None,
        order: None,
    };
    let background = proto::PanelOffer {
        scope: proto::PanelScope::Thread,
        extension_point: Some(DRAWER_POINT.into()),
        summary: Some("summary".into()),
        order: Some(1),
        ..offer("hal.background", "drawer", None)
    };
    proto::Catalog {
        fences: Vec::new(),
        panels: vec![
            offer("hal.files", "pane", None),
            background,
            offer("site.checks", "checks", Some("/site")),
        ],
        links: Vec::new(),
        viewers: Vec::new(),
        entries: Vec::new(),
    }
}

fn desktop(show: &str, project: Option<&str>, thread: Option<&str>) -> Mount {
    Mount {
        form_factor: proto::FormFactor::Desktop,
        thread: thread.map(Into::into),
        ..mounting(show, project)
    }
}

fn desktop_view(reference: &str, project: Option<&str>) -> RemoteView {
    RemoteView {
        reference: reference.into(),
        project: project.map(Into::into),
        form_factor: t::FormFactor::Desktop,
        ..view("hal.files")
    }
}

#[test]
fn only_a_computers_connection_mounts_desktop_views() {
    let (app, _rx) = app();
    app.update(|cx| {
        offer_panels(cx);
        let phone_catalog = cx.global::<RemoteViews>().catalog.clone();
        set_catalog(phone_catalog, computer_offers(), cx);
        let err = |r: Result<(), Refused>| match r {
            Err(Refused::Error(e)) => e,
            other => panic!("{other:?}"),
        };
        // The phone (connection 1): never the Mac's layout.
        let e = err(super::mount(1, 1, desktop("panel:hal.files/pane", None, None), cx));
        assert!(e.contains("as the host computer's"), "{e}");
        // A computer's connection that wasn't granted it (an older client).
        computer(2, false, cx);
        let e = err(super::mount(2, 1, desktop("panel:hal.files/pane", None, None), cx));
        assert!(e.contains("as the host computer's"), "{e}");
        // Granted: what the computer catalog offers, with any context.
        computer(4, true, cx);
        super::mount(4, 1, desktop("panel:hal.files/pane", None, None), cx).unwrap();
        super::mount(4, 2, desktop("panel:hal.files/pane", Some("/other"), None), cx).unwrap();
        let m = desktop("panel:hal.background/summary", None, Some("t-1"));
        super::mount(4, 3, m, cx).unwrap();
        // Not offered (yet, or not in that project): mounted again later.
        let later = super::mount(4, 4, desktop("panel:hal.nope/x", None, None), cx);
        assert!(matches!(later, Err(Refused::NotOffered(_))), "{later:?}");
        let other =
            super::mount(4, 4, desktop("panel:site.checks/checks", Some("/other"), None), cx);
        assert!(matches!(other, Err(Refused::NotOffered(_))), "{other:?}");
        // The project and thread are still the ones it was sent.
        let e = err(super::mount(4, 4, desktop("panel:hal.files/pane", Some("/etc"), None), cx));
        assert!(e.contains("no project"), "{e}");
        // A file a panel opened: by the panel that shows files here (none
        // yet: its plugins are still loading), not by the catalog.
        let file = super::mount(4, 6, desktop("file:/site/a.rs", Some("/site"), None), cx);
        assert!(matches!(&file, Err(Refused::NotOffered(e)) if e.contains("starting")), "{file:?}");
        // Not a new terminal: a computer's terminals don't take input yet.
        let e = err(super::mount(4, 9, desktop("terminal:new", Some("/site"), None), cx));
        assert!(e.contains("new terminal"), "{e}");
        let launcher = super::mount(4, 10, desktop("hal.changes:new", Some("/site"), None), cx);
        assert!(matches!(launcher, Err(Refused::NotOffered(_))), "{launcher:?}");
        // A computer's phone-layout mount goes by the phone catalog.
        let phone = super::mount(4, 5, mounting("panel:hal.files/pane", Some("/site")), cx);
        assert!(matches!(phone, Err(Refused::NotOffered(_))), "{phone:?}");
        // Shown for a thread that has gone since: a project's pane shows
        // its project, the thread's own drawer section is refused, saying
        // so without the id.
        super::mount(4, 7, desktop("panel:hal.files/pane", Some("/site"), Some("gone")), cx)
            .unwrap();
        let m = desktop("panel:hal.background/drawer", Some("/site"), Some("gone"));
        let e = err(super::mount(4, 8, m, cx));
        assert!(e.contains("isn't on the remote computer any more"), "{e}");
    });
}

/// Register the compatibility fixture's inert renderer with this test's
/// viewer claims. A real instance is needed for registry resolution.
fn load_catalog_plugin(id: &str, origin: registry::Origin, kinds: &[&str], cx: &mut App) {
    use crate::plugins::runtime::runtime;
    use wasmtime::component::Component;

    static COMPONENT: std::sync::OnceLock<Component> = std::sync::OnceLock::new();
    let rt = runtime().unwrap();
    let component = COMPONENT.get_or_init(|| {
        Component::new(rt.engine(), include_bytes!("../plugins/fixtures/compat_probe.wasm"))
            .unwrap()
    });
    let (instance, mut manifest) = rt.instantiate(component, BTreeMap::new(), cx).unwrap();
    manifest.id = id.into();
    manifest.panels = ["pane", "parent"]
        .into_iter()
        .map(|name| t::SurfaceInfo {
            name: name.into(),
            title: name.into(),
            description: String::new(),
            window: None,
            form_factors: Vec::new(),
            phone_scope: t::PanelScope::Project,
            icon: None,
            desktop: true,
            computers: true,
            listed: true,
        })
        .collect();
    manifest.viewers = kinds
        .iter()
        .map(|&kind| t::ViewerInfo { kind: kind.into(), panel: "pane".into() })
        .collect();
    let mut entry = registry::PluginEntry::new(id.into(), origin, None, Default::default());
    entry.manifest = Some(manifest);
    entry.instance = Some(std::rc::Rc::new(std::cell::RefCell::new(instance)));
    entry.generation = 1;
    let registry = cx.global_mut::<registry::PluginRegistry>();
    registry.entries.push(entry);
    registry.ready = true;
}

fn publish_launcher(plugin: &str, reference: &str, resolves_in_place: bool, cx: &mut App) {
    // The tests apply the rebuilt catalog explicitly so they can also
    // exercise mounts against the catalog sent before a viewer changed.
    cx.global_mut::<Remote>().catalog_pending = true;
    crate::plugins::screen::publish(plugin, vec![launcher_entry(reference, resolves_in_place)], cx);
}

#[test]
fn a_desktop_launcher_requires_the_current_viewers_own_offer() {
    let (app, _rx) = app();
    app.update(|cx| {
        offer_panels(cx);
        let (_desktop_rx, _) = computer(4, true, cx);
        load_catalog_plugin("test.publisher", registry::Origin::Builtin, &[], cx);
        load_catalog_plugin("test.viewer", registry::Origin::Builtin, &["foo"], cx);
        let show = "foo:new";
        let denied =
            || Err(Refused::NotOffered("“foo:new” isn't offered to other computers.".into()));

        publish_launcher("test.publisher", show, true, cx);
        assert!(computer_entries(cx).is_empty());
        set_catalog(phone_catalog(cx), computer_catalog(cx), cx);
        assert_eq!(super::mount(4, 1, desktop(show, Some("/site"), None), cx), denied());

        publish_launcher("test.viewer", show, true, cx);
        set_catalog(phone_catalog(cx), computer_catalog(cx), cx);
        super::mount(4, 1, desktop(show, Some("/site"), None), cx).unwrap();
        assert_eq!(cx.global::<RemoteViews>().views[&(4, 1)].plugin, "test.viewer");

        // The user viewer takes over before the client gets a fresh catalog.
        load_catalog_plugin("test.override", registry::Origin::User, &["foo"], cx);
        assert_eq!(registry::resolve_reference(show, cx).unwrap(), "test.override/pane");
        assert!(cx.global::<RemoteViews>().computer_catalog.offers_entry(show, Some("/site")));
        assert_eq!(super::mount(4, 2, desktop(show, Some("/site"), None), cx), denied());
        assert!(computer_entries(cx).is_empty());
    });
}

#[test]
fn withdrawing_a_launcher_offer_drops_the_pane_and_slot_but_keeps_the_file() {
    let (app, _rx) = app();
    app.update(|cx| {
        offer_panels(cx);
        let (rx, _) = computer(4, true, cx);
        let plugin = "test.viewer";
        let show = "x:new";
        load_catalog_plugin(plugin, registry::Origin::Builtin, &["x", "file", "terminal"], cx);
        set_catalog(phone_catalog(cx), computer_catalog(cx), cx);
        super::mount(4, 1, desktop("panel:test.viewer/parent", Some("/site"), None), cx).unwrap();
        let parent = cx.global_mut::<RemoteViews>().views.get_mut(&(4, 1)).unwrap();
        parent.named.slots.extend([
            ("launcher".into(), show.into(), String::new()),
            ("terminal".into(), "terminal:new".into(), String::new()),
        ]);

        // The request says Phone, but its slot inherits the parent's Desktop layout.
        let launcher_slot = || into_slot(show, "", 1, "launcher");
        let denied =
            || Err(Refused::NotOffered("“x:new” isn't offered to other computers.".into()));
        assert_eq!(super::mount(4, 2, launcher_slot(), cx), denied());
        assert_eq!(
            super::mount(4, 2, into_slot("terminal:new", "", 1, "terminal"), cx),
            Err(Refused::Error(NEW_TERMINAL_REFUSAL.into()))
        );

        publish_launcher(plugin, show, true, cx);
        set_catalog(phone_catalog(cx), computer_catalog(cx), cx);
        super::mount(4, 2, launcher_slot(), cx).unwrap();
        super::mount(4, 3, desktop(show, Some("/site"), None), cx).unwrap();
        super::mount(4, 4, desktop("file:/site/a.rs", Some("/site"), None), cx).unwrap();
        let views = &cx.global::<RemoteViews>().views;
        assert_eq!(views[&(4, 2)].form_factor, t::FormFactor::Desktop);
        assert_eq!(views[&(4, 2)].project.as_deref(), Some("/site"));
        assert!(views.contains_key(&(4, 3)) && views.contains_key(&(4, 4)));
        sent(&rx);

        publish_launcher(plugin, show, false, cx);
        let published = crate::plugins::screen::published(cx);
        assert_eq!(published.len(), 1);
        assert_eq!(published[0].1.reference, show);
        assert!(!published[0].1.resolves_in_place);
        set_catalog(phone_catalog(cx), computer_catalog(cx), cx);
        let remaining: Vec<_> = cx.global::<RemoteViews>().views.keys().copied().collect();
        assert_eq!(remaining, [(4, 1), (4, 4)]);
        let gone: Vec<_> = sent(&rx)
            .iter()
            .map(|m| {
                (
                    m["event"].as_str() == Some("view_gone"),
                    m["view"].as_u64(),
                    m["not_offered"].as_bool(),
                )
            })
            .collect();
        assert_eq!(gone, [(true, Some(2), Some(true)), (true, Some(3), Some(true))]);
        assert_eq!(super::mount(4, 3, desktop(show, Some("/site"), None), cx), denied());
    });
}

#[test]
fn a_same_id_reload_only_offers_the_replacement_builds_entries() {
    use crate::plugins::screen;

    let (app, _rx) = app();
    app.update(|cx| {
        let state = gpui::AppContext::new(cx, |cx| {
            crate::app_state::AppState::new(None, Default::default(), cx)
        });
        cx.set_global(crate::app_state::AppStateHandle(state));
        offer_panels(cx);
        let (rx, _) = computer(4, true, cx);
        let plugin = "test.viewer";
        let show = "x:new";
        load_catalog_plugin(plugin, registry::Origin::Builtin, &["x"], cx);
        let local_entries = |cx: &App| -> Vec<String> {
            screen::catalog(cx)
                .into_iter()
                .filter(|item| item.plugin == plugin)
                .map(|item| item.entry.reference)
                .collect()
        };
        cx.global_mut::<Remote>().catalog_pending = true;
        screen::publish(
            plugin,
            vec![launcher_entry(show, true), launcher_entry("x:old", false)],
            cx,
        );
        set_catalog(phone_catalog(cx), computer_catalog(cx), cx);
        assert_eq!(local_entries(cx), [show, "x:old"]);
        let request = || desktop(show, Some("/site"), None);
        super::mount(4, 1, request(), cx).unwrap();
        assert!(cx.global::<RemoteViews>().views.contains_key(&(4, 1)));
        sent(&rx);

        // The replacement keeps the same viewer and republishes its launcher during init.
        screen::forget_plugin(plugin, cx);
        publish_launcher(plugin, show, true, cx);
        set_catalog(phone_catalog(cx), computer_catalog(cx), cx);
        assert_eq!(local_entries(cx), [show]);
        assert!(cx.global::<RemoteViews>().views.contains_key(&(4, 1)));
        assert!(sent(&rx).is_empty());
        super::mount(4, 2, request(), cx).unwrap();
        assert!(cx.global::<RemoteViews>().views.contains_key(&(4, 2)));
        super::unmount(4, 2, cx);
        sent(&rx);

        // A subsequent replacement keeps the viewer and publishes nothing.
        screen::forget_plugin(plugin, cx);
        set_catalog(phone_catalog(cx), computer_catalog(cx), cx);
        assert!(local_entries(cx).is_empty());
        assert!(cx.global::<RemoteViews>().views.is_empty());
        let messages = sent(&rx);
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(messages[0]["event"], "view_gone");
        assert_eq!(messages[0]["view"], 1);
        assert_eq!(messages[0]["not_offered"], true);
        assert_eq!(
            super::mount(4, 1, request(), cx),
            Err(Refused::NotOffered("“x:new” isn't offered to other computers.".into()))
        );
    });
}

#[test]
fn a_renamed_copy_cannot_leave_its_launcher_offer_with_the_builtin() {
    use crate::plugins::manager::adopt_publications;

    let (app, _rx) = app();
    app.update(|cx| {
        offer_panels(cx);
        let (rx, _) = computer(4, true, cx);
        let old_id = "test.viewer";
        let new_id = "test.renamed";
        let show = "x:new";
        load_catalog_plugin(old_id, registry::Origin::Builtin, &["x"], cx);
        load_catalog_plugin(old_id, registry::Origin::User, &["x"], cx);
        let serving = |cx: &App| {
            cx.global::<registry::PluginRegistry>()
                .active(old_id, cx.global::<UiConfig>())
                .unwrap()
                .origin
        };
        assert_eq!(serving(cx), registry::Origin::User);
        publish_launcher(old_id, show, true, cx);
        set_catalog(phone_catalog(cx), computer_catalog(cx), cx);
        let request = || desktop(show, Some("/site"), None);
        super::mount(4, 1, request(), cx).unwrap();
        assert!(cx.global::<RemoteViews>().views.contains_key(&(4, 1)));
        sent(&rx);

        // Simulate swap_in replacing the copy's manifest, then apply the
        // same publication cleanup and rebuild the computer catalog.
        let copy = cx.global_mut::<registry::PluginRegistry>().entries.last_mut().unwrap();
        let manifest = copy.manifest.as_mut().unwrap();
        manifest.id = new_id.into();
        manifest.viewers.clear();
        adopt_publications(Some(old_id), new_id, false, cx);
        set_catalog(phone_catalog(cx), computer_catalog(cx), cx);
        assert_eq!(serving(cx), registry::Origin::Builtin);
        assert!(cx.global::<RemoteViews>().views.is_empty());
        let messages = sent(&rx);
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(messages[0]["event"], "view_gone");
        assert_eq!(messages[0]["view"], 1);
        assert_eq!(messages[0]["not_offered"], true);
        assert_eq!(
            super::mount(4, 1, request(), cx),
            Err(Refused::NotOffered("“x:new” isn't offered to other computers.".into()))
        );

        publish_launcher(old_id, show, true, cx);
        set_catalog(phone_catalog(cx), computer_catalog(cx), cx);
        super::mount(4, 1, request(), cx).unwrap();
        assert!(cx.global::<RemoteViews>().views.contains_key(&(4, 1)));
    });
}

#[test]
fn an_old_phone_and_a_new_computer_each_keep_their_own_catalog() {
    let (app, phone_rx) = app();
    app.update(|cx| {
        offer_panels(cx);
        let (_desk_rx, _) = computer(2, true, cx);
        let views = &mut cx.global_mut::<RemoteViews>().views;
        // The phone's Tasks, the computer's Files.
        views.insert(
            (1, 1),
            RemoteView {
                reference: "panel:me.tasks/tasks".into(),
                project: Some("/site".into()),
                ..view("me.tasks")
            },
        );
        views.insert((2, 1), desktop_view("panel:hal.files/pane", None));
        let phone = cx.global::<RemoteViews>().catalog.clone();
        // A hot swap where the computer catalog changes: the phone's view
        // stays, as does the computer's while Files is offered.
        set_catalog(phone.clone(), computer_offers(), cx);
        let left: Vec<_> = cx.global::<RemoteViews>().views.keys().copied().collect();
        assert_eq!(left, [(1, 1), (2, 1)]);
        // Restarted in place before the plugins load: both catalogs empty,
        // both views wait (`not_offered`), each told on its own connection.
        set_catalog(proto::Catalog::default(), proto::Catalog::default(), cx);
        assert!(cx.global::<RemoteViews>().views.is_empty());
        // Files goes from the computer catalog alone: the phone's Tasks
        // (offered by the phone catalog) is unaffected.
        cx.global_mut::<RemoteViews>().views.insert(
            (1, 1),
            RemoteView {
                reference: "panel:me.tasks/tasks".into(),
                project: Some("/site".into()),
                ..view("me.tasks")
            },
        );
        let mut fewer = computer_offers();
        fewer.panels.retain(|p| p.plugin != "hal.files");
        set_catalog(phone, fewer, cx);
        assert_eq!(cx.global::<RemoteViews>().views.keys().copied().collect::<Vec<_>>(), [(1, 1)]);
    });
    let phone: Vec<_> = sent(&phone_rx);
    assert_eq!(phone.len(), 1, "only its own view's gone: {phone:?}");
    assert_eq!(
        (phone[0]["view"].as_u64(), &phone[0]["not_offered"]),
        (Some(1), &serde_json::json!(true))
    );
}

#[test]
fn a_computer_unpaired_mid_mount_is_refused() {
    let (app, _rx) = app();
    app.update(|cx| {
        offer_panels(cx);
        let (_rx, device) = computer(2, true, cx);
        cx.global_mut::<RemoteViews>()
            .views
            .insert((2, 1), desktop_view("panel:hal.files/pane", None));
        // Forgotten in memory first (as the host call does), before its
        // connections are dropped: a request meanwhile is refused.
        super::super::SHARED.devices.peek().as_mut().unwrap().revoke(&device);
        let e = super::action(2, 1, "x".into(), cx).unwrap_err();
        assert!(e.contains("as the host computer's"), "{e}");
        let e = super::resize(2, 1, (10., 10.), cx).unwrap_err();
        assert!(e.contains("as the host computer's"), "{e}");
    });
}

#[test]
fn hover_styles_go_to_a_desktop_view_and_never_to_a_phone() {
    let hovered = || {
        let mut tree = tree("copy");
        tree[0].hover = vec![t::Style::Opacity(0.5)];
        tree
    };
    let mut images = Images::default();
    let scene = |_: &str| None;
    let mut phone = view("p");
    let out = apply(&mut phone, 1, nodes(hovered()), &scene, &mut images).unwrap();
    let mut desk = RemoteView { form_factor: t::FormFactor::Desktop, ..view("p") };
    let desk_out = apply(&mut desk, 1, nodes(hovered()), &scene, &mut images).unwrap();
    let tree_of = |out: &[String]| -> serde_json::Value {
        let view = out.iter().find(|m| m.contains("\"event\":\"view\"")).unwrap();
        serde_json::from_str::<serde_json::Value>(view).unwrap()["nodes"].clone()
    };
    // The phone's tree is what it was before hover existed, byte for byte.
    let mut plain = view("p");
    let plain_out = apply(&mut plain, 1, nodes(tree("copy")), &scene, &mut images).unwrap();
    assert_eq!(out, plain_out);
    assert!(tree_of(&out)[0].get("hover").is_none());
    assert_eq!(tree_of(&desk_out)[0]["hover"], serde_json::json!([{"t": "opacity", "v": 0.5}]));
}

#[test]
fn view_keys_are_a_desktop_views_only_and_only_those_it_was_sent() {
    let (app, _rx) = app();
    app.update(|cx| {
        let (_desk_rx, _) = computer(2, true, cx);
        let offers = vec![
            wire::KeyOffer { name: "stop".into(), defaults: vec!["shift-s".into()] },
            wire::KeyOffer { name: "escape".into(), defaults: vec!["escape".into()] },
        ];
        // Only a desktop view's, only keys it was sent, only while allowed.
        let views = &mut cx.global_mut::<RemoteViews>().views;
        views.insert(
            (2, 1),
            RemoteView {
                keys: Some(offers.clone()),
                ..desktop_view("panel:hal.background/drawer", None)
            },
        );
        views.insert((2, 2), RemoteView { keys: Some(offers), ..view("hal.background") });
        let e = super::view_key(2, 2, "stop", cx).unwrap_err();
        assert!(e.contains("Only a desktop view"), "{e}");
        let e = super::view_key(2, 1, "shift-q", cx).unwrap_err();
        assert!(e.contains("doesn't take that key"), "{e}");
        // Its plugin isn't running here, so its views take no keys now.
        let e = super::view_key(2, 1, "stop", cx).unwrap_err();
        assert!(e.contains("isn't running"), "{e}");
        // Not while the computer may not use panels.
        let device = cx.global::<Remote>().conns[&2].device.clone();
        super::super::SHARED.devices.peek().as_mut().unwrap().revoke(&device);
        let e = super::view_key(2, 1, "stop", cx).unwrap_err();
        assert!(e.contains("as the host computer's"), "{e}");
    });
}

#[test]
fn a_desktop_views_effects_land_on_its_computer_by_the_dispositions() {
    let (app, _rx) = app();
    let (desk_rx, png) = app.update(|cx| {
        let (rx, _) = computer(2, true, cx);
        cx.global_mut::<RemoteViews>().views.insert(
            (2, 1),
            RemoteView { view_id: 77, ..desktop_view("panel:hal.files/pane", None) },
        );
        let origin = RemoteOrigin {
            origin: PhoneOrigin { conn: 2, view: 1 },
            mount: Some(MountContext {
                view_id: 77,
                project: Some("/site".into()),
                ..MountContext::default()
            }),
        };
        let spec = t::NotificationSpec {
            key: "k".into(),
            kind: "files.saved".into(),
            level: t::NotificationLevel::Success,
            title: "Saved".into(),
            body: Some("a.rs".into()),
            open: None,
            actions: Vec::new(),
            sticky: false,
        };
        let png = vec![0x89, b'P', b'N', b'G'];
        let kept = phone_effects(
            "hal.files",
            &origin,
            vec![
                Effect::Copy("x".into()),
                Effect::Open("panel:hal.git-history/log".into(), t::Placement::Auto),
                Effect::OpenInTab("file:/site/a.rs".into()),
                Effect::Open("thread:t-1".into(), t::Placement::Auto),
                Effect::OpenUrl("https://example.com".into()),
                Effect::ScrollToNode("row-3".into()),
                Effect::ScrollToChild("list".into(), 4),
                Effect::FocusInput("search".into()),
                Effect::FocusViewItself(77),
                Effect::FocusView(12),
                Effect::CopyImage(png.clone()),
                Effect::Notify(1, "Files".into(), spec),
                Effect::OpenModal("p/x".into(), "{}".into()),
                Effect::Screenshot(std::path::PathBuf::new(), 0),
                Effect::RequestRender,
            ],
            cx,
        );
        let kept: Vec<String> = kept.iter().map(|e| format!("{e:?}")).collect();
        assert_eq!(kept.len(), 1, "data effects stay: {kept:?}");
        (rx, png)
    });
    let sent = sent(&desk_rx);
    let events: Vec<&str> = sent.iter().filter_map(|m| m["event"].as_str()).collect();
    assert_eq!(
        events,
        [
            "copy_text",
            "open",
            "open",
            "open_thread",
            "open_url",
            "view_scroll",
            "view_scroll",
            "view_focus",
            "view_focus",
            "copy_image",
            "toast"
        ],
        "{sent:?}"
    );
    // Named by their view, so the computer can drop them if it went.
    for ix in [0, 3, 4] {
        assert_eq!(sent[ix]["view"], 1, "{}", sent[ix]);
    }
    assert_eq!(sent[1]["reference"], "panel:hal.git-history/log");
    assert_eq!((&sent[2]["reference"], &sent[2]["tab"]), (&"file:/site/a.rs".into(), &true.into()));
    assert_eq!(sent[6]["child"], 4);
    assert_eq!(sent[7]["input"], "search");
    assert!(sent[8].get("input").is_none(), "the view itself");
    let toast = &sent[10];
    assert_eq!(
        (toast["title"].as_str(), toast["level"].as_str()),
        (Some("Saved"), Some("success"))
    );
    assert_eq!(toast["view"], 1);
    // The picture is served to that computer alone.
    let image = proto::ImageRef(sent[9]["image"].as_str().unwrap().to_owned());
    app.update(|cx| {
        let images = &cx.global::<Remote>().images;
        assert_eq!(images.copied_for(&image, 2).as_deref(), Some(png.as_slice()));
        assert!(images.copied_for(&image, 1).is_none(), "not another connection's");
    });
}

#[test]
fn a_file_views_line_goes_to_the_view_it_came_from_only() {
    let path = std::env::temp_dir().join(format!("hal-views-cursor-{}.txt", std::process::id()));
    std::fs::write(&path, "a\nb\n").unwrap();
    let file = crate::textfiles::TextFile::open(&path).unwrap();
    for _ in 0..500 {
        if file.is_indexed() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(file.is_indexed());
    let last = file.line_count() - 1;
    let (app, phone_rx) = app();
    let desk_rx = app.update(|cx| {
        let (rx, _) = computer(2, true, cx);
        cx.global_mut::<RemoteViews>()
            .views
            .insert((2, 1), RemoteView { view_id: 77, ..desktop_view("file:/site/a.rs", None) });
        let desktop = RemoteOrigin {
            origin: PhoneOrigin { conn: 2, view: 1 },
            mount: Some(MountContext { view_id: 77, ..MountContext::default() }),
        };
        crate::textfiles::open_as("hal.viewer", 3, file.clone());
        let effects = || vec![Effect::FileViewScroll(3, 9_000), Effect::FileViewReveal(3, 41)];
        // Neither applies here: no view of this Mac's moves.
        assert!(phone_effects("hal.viewer", &desktop, effects(), cx).is_empty());
        // Its next find starts from the line gone to (past the end of a file
        // read through: its last line): that view's, only.
        let key = crate::textfiles::mount_key(&desktop);
        assert_eq!(file.remote_cursor(key), Some(last));
        assert!(super::mount_live(key, cx));
        assert!(!super::mount_live((key.0, key.1, key.2 + 1), cx), "another mount, same handle");
        assert!(!super::mount_live((key.0, key.1 + 1, key.2), cx));
        assert_eq!(file.remote_cursor((key.0, key.1, key.2 + 1)), None, "mounted again");
        assert_eq!(*file.pending_cursor.lock().unwrap(), None, "this computer's views'");
        // A phone draws no file view: dropped, as before.
        test_mount(1, 4, false, cx);
        let phone = RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 4 }, mount: None };
        assert!(phone_effects("hal.viewer", &phone, effects(), cx).is_empty());
        rx
    });
    let to_desk = sent(&desk_rx);
    let lines: Vec<_> = to_desk
        .iter()
        .map(|m| {
            assert_eq!(m["event"], "file_view_scroll", "{m}");
            assert_eq!((&m["view"], &m["file"]), (&1.into(), &3.into()), "its own view: {m}");
            (m["line"].as_u64(), m["reveal"].as_bool())
        })
        .collect();
    assert_eq!(lines, [(Some(9_000), None), (Some(41), Some(true))]);
    assert!(sent(&phone_rx).is_empty());
}

#[test]
fn an_effect_for_a_view_thats_gone_lands_nowhere() {
    let (app, phone_rx) = app();
    let desk_rx = app.update(|cx| {
        let (rx, device) = computer(2, true, cx);
        let origin = |view| RemoteOrigin {
            origin: PhoneOrigin { conn: 2, view },
            mount: Some(MountContext { view_id: 1, ..MountContext::default() }),
        };
        // A delayed `open` (a timer's, a worker reply's) after its view was
        // unmounted: nothing reaches the computer, the data still applies.
        let effects = || {
            vec![
                Effect::Open("panel:p/x".into(), t::Placement::Auto),
                Effect::FileViewScroll(3, 40),
                Effect::FileViewReveal(3, 41),
                Effect::Copy("x".into()),
                Effect::RequestRender,
            ]
        };
        let kept = phone_effects("p", &origin(5), effects(), cx);
        assert_eq!(kept.len(), 1);
        // Mounted, but the computer may no longer use panels.
        test_mount(2, 6, true, cx);
        super::super::SHARED.devices.peek().as_mut().unwrap().revoke(&device);
        let kept = phone_effects("p", &origin(6), effects(), cx);
        assert_eq!(kept.len(), 1);
        // A phone's, after its connection went: nothing (and no panic).
        let phone = RemoteOrigin { origin: PhoneOrigin { conn: 9, view: 1 }, mount: None };
        assert_eq!(phone_effects("p", &phone, effects(), cx).len(), 1);
        rx
    });
    assert!(sent(&desk_rx).is_empty());
    assert!(sent(&phone_rx).is_empty());
}

#[test]
fn only_the_rows_asked_for_last_are_held_and_drawn_again() {
    let mut held: HashMap<String, SentRow> =
        (0..10).map(|i| (format!("k{i}"), SentRow { asked: i, ..SentRow::default() })).collect();
    forget_oldest_rows(&mut held, 4);
    let mut left: Vec<&str> = held.keys().map(String::as_str).collect();
    left.sort_unstable();
    assert_eq!(left, ["k6", "k7", "k8", "k9"]);
    // Asked for again, an old one counts as new.
    held.insert("k0".into(), SentRow { asked: 11, ..SentRow::default() });
    forget_oldest_rows(&mut held, 4);
    assert!(held.contains_key("k0") && !held.contains_key("k6"));
    forget_oldest_rows(&mut held, 10);
    assert_eq!(held.len(), 4, "under the bound: nothing goes");
}

/// Since remote renders and timers carry their origin, a phone's effects
/// are checked at delivery too: one for a view the phone unmounted (its
/// connection still up) lands nowhere; one for a view it still shows goes
/// exactly as before (see `a_phones_copy_reaches_the_phone…`).
#[test]
fn a_phones_copy_for_a_view_it_unmounted_is_dropped() {
    let (app, rx) = app();
    app.update(|cx| {
        test_mount(1, 5, false, cx);
        super::unmount(1, 5, cx);
        let origin = RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 5 }, mount: None };
        let kept = phone_effects("p", &origin, vec![Effect::Copy("x".into())], cx);
        assert!(kept.is_empty());
    });
    assert!(sent(&rx).is_empty());
}

fn launcher_entry(reference: &str, resolves_in_place: bool) -> t::CatalogEntry {
    t::CatalogEntry {
        reference: reference.into(),
        title: String::new(),
        icon: None,
        detail: None,
        busy: false,
        status: None,
        keywords: Vec::new(),
        resolves_in_place,
    }
}

/// A paired computer's picker gets what plugins published, but no launcher
/// that does something when drawn (a new terminal would be a shell here
/// that computer can't type into): only launchers whose plugin declared
/// `resolves_in_place`, and never `terminal:new`.
#[test]
fn a_computer_is_offered_no_launcher_that_acts_when_drawn() {
    let entry = launcher_entry;
    assert!(super::offered_entry(&entry("hal.changes.pane:new", true)));
    assert!(super::offered_entry(&entry("hal.git-history:new", true)));
    assert!(super::offered_entry(&entry("me.thing:new", true)), "third-party in-place launcher");
    assert!(super::offered_entry(&entry("hal.git-history:/srv/repo", false)));
    assert!(!super::offered_entry(&entry("terminal:new", false)));
    assert!(
        !super::offered_entry(&entry("terminal:new", true)),
        "terminal:new stays refused even if flagged"
    );
    assert!(super::offered_entry(&entry("terminal:t-3", false)), "a terminal: read-only");
    assert!(!super::offered_entry(&entry("hal.usage:new", false)), "offered as an app panel");
    assert!(super::offered_entry(&entry("hal.usage:t-1", false)), "open usage tab stays");
    assert!(!super::offered_entry(&entry("about:new", false)));
    assert!(!super::offered_entry(&entry("hal.github-pr:new", false)));
    assert!(!super::offered_entry(&entry("me.thing:new", false)), "unflagged launcher stays out");
}

#[test]
fn focus_view_and_keybindings_are_desktop_only_and_track_state() {
    let (app, _phone_rx) = app();
    app.update(|cx| {
        let (_rx, _device) = computer(2, true, cx);
        cx.global_mut::<registry::PluginRegistry>().ready = false;
        test_mount(2, 10, true, cx);
        test_mount(2, 11, true, cx);
        for handle in [10, 11] {
            cx.global_mut::<RemoteViews>().views.get_mut(&(2, handle)).unwrap().pending = true;
        }
        // Phone connection (conn 1) is refused.
        assert!(super::focus_view(1, Some(10), cx).is_err());

        // Before the first FocusView on a connection (older client compatibility),
        // views report focused = true so hints keep showing.
        {
            let rv = cx.global::<RemoteViews>();
            assert!(!rv.seen_focus.contains(&2));
            assert!(rv.views[&(2, 10)].origin(2, 10, false).mount.unwrap().focused);
            assert!(rv.views[&(2, 11)].origin(2, 11, false).mount.unwrap().focused);
        }

        // Focus view 10, then move to 11, then clear.
        super::focus_view(2, Some(10), cx).unwrap();
        assert!(cx.global::<RemoteViews>().seen_focus.contains(&2));
        assert!(cx.global::<RemoteViews>().views[&(2, 10)].focused);
        assert!(!cx.global::<RemoteViews>().views[&(2, 11)].focused);
        assert!(
            cx.global::<RemoteViews>().views[&(2, 10)].origin(2, 10, true).mount.unwrap().focused
        );
        assert!(
            !cx.global::<RemoteViews>().views[&(2, 11)].origin(2, 11, true).mount.unwrap().focused
        );

        // Repeating the same focus is a no-op.
        super::focus_view(2, Some(10), cx).unwrap();
        assert!(cx.global::<RemoteViews>().views[&(2, 10)].focused);

        super::focus_view(2, Some(11), cx).unwrap();
        assert!(!cx.global::<RemoteViews>().views[&(2, 10)].focused);
        assert!(cx.global::<RemoteViews>().views[&(2, 11)].focused);

        super::focus_view(2, None, cx).unwrap();
        assert!(!cx.global::<RemoteViews>().views[&(2, 10)].focused);
        assert!(!cx.global::<RemoteViews>().views[&(2, 11)].focused);

        // Keybinding overrides are filtered to keys offered on the view and rejected on phones.
        cx.global_mut::<RemoteViews>().views.get_mut(&(2, 10)).unwrap().keys =
            Some(vec![proto::KeyOffer { name: "mention".into(), defaults: vec!["m".into()] }]);
        let mut keys = BTreeMap::new();
        keys.insert("mention".into(), vec!["g".into()]);
        keys.insert("unoffered".into(), vec!["z".into()]);
        super::view_keybindings(2, 10, keys.clone(), cx).unwrap();
        let stored = &*cx.global::<RemoteViews>().views[&(2, 10)].client_keys;
        assert_eq!(stored.len(), 1);
        assert_eq!(stored.get("mention"), Some(&vec!["g".into()]));
        assert!(!stored.contains_key("unoffered"));
        test_mount(1, 20, false, cx);
        assert!(super::view_keybindings(1, 20, keys, cx).is_err());

        // A desktop remote render's SetViewKeys passes through as a normal host effect
        // (B's local bindings come from host::keys_for, never A's overrides).
        let origin = cx.global::<RemoteViews>().views[&(2, 10)].origin(2, 10, true);
        let kept = phone_effects("p", &origin, vec![Effect::SetViewKeys(vec!["m".into()])], cx);
        assert!(matches!(kept.as_slice(), [Effect::SetViewKeys(ks)] if ks == &["m"]));

        // Closing the connection forgets its focus-tracking bit.
        super::closed(2, cx);
        assert!(!cx.global::<RemoteViews>().seen_focus.contains(&2));
    });
}

/// A computer granted payload events, with a view that has sent its tree.
fn event_view(conn: u64, handle: u64, plugin: &str, tree: Vec<t::Node>, cx: &mut App) {
    let mut v = view(plugin);
    v.form_factor = t::FormFactor::Desktop;
    v.events = true;
    apply(&mut v, handle, nodes(tree), &|_| None, &mut Images::default()).unwrap();
    cx.global_mut::<RemoteViews>().views.insert((conn, handle), v);
}

fn event_computer(conn: u64, cx: &mut App) {
    computer(conn, true, cx);
    cx.global_mut::<Remote>().conns.get_mut(&conn).unwrap().granted.desktop_events = true;
}

fn event_probe(cx: &mut App) -> &'static str {
    use crate::plugins::runtime::runtime;

    let plugin = "test.compat-probe";
    let runtime = runtime().unwrap();
    let wasm = include_bytes!("../plugins/fixtures/compat_probe.wasm");
    let component = wasmtime::component::Component::new(runtime.engine(), wasm).unwrap();
    let (instance, manifest) = runtime.instantiate(&component, BTreeMap::new(), cx).unwrap();
    let mut entry = registry::tests::entry("probe", registry::Origin::Builtin, plugin);
    entry.manifest = Some(manifest);
    entry.generation = 1;
    entry.instance = Some(std::rc::Rc::new(std::cell::RefCell::new(instance)));
    entry.sliders = vec![("idle".into(), 8), ("hidden".into(), 4), ("degenerate".into(), 1)];
    cx.set_global(registry::tests::registry(vec![entry]));
    plugin
}

#[test]
fn hovers_reach_the_plugin_only_for_hover_handlers_in_the_tree() {
    use registry::tests::{DISPATCHED, DISPATCHED_EVENTS};
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        event_view(
            1,
            5,
            "p",
            vec![node(
                t::NodeKind::Container,
                vec![],
                vec![(t::EventKind::Hover, "h"), (t::EventKind::Click, "click")],
            )],
            cx,
        );
        DISPATCHED.take();
        DISPATCHED_EVENTS.take();
        assert!(hover(1, 5, "missing", true, cx).is_err());
        assert!(hover(1, 5, "click", true, cx).is_err());
        test_mount(1, 6, false, cx);
        assert!(hover(1, 6, "h", true, cx).is_err());
        cx.global_mut::<RemoteViews>().views.get_mut(&(1, 5)).unwrap().events = false;
        assert!(hover(1, 5, "h", true, cx).is_err());
        cx.global_mut::<RemoteViews>().views.get_mut(&(1, 5)).unwrap().events = true;
        hover(1, 5, "h", true, cx).unwrap();
        assert!(DISPATCHED_EVENTS.take().is_empty(), "paced: with the next batch");
        flush_paced(cx);
        assert!(matches!(DISPATCHED_EVENTS.take().as_slice(), [(p, t::UiEvent::Action(action))]
            if p == "p" && action == "h:in"));
        assert!(matches!(
            DISPATCHED.take().as_slice(),
            [Some(RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 5 }, mount: Some(_) })]
        ));
    });
}

#[test]
fn slides_are_checked_against_the_plugins_sliders_and_the_tree() {
    use registry::tests::DISPATCHED_EVENTS;
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        let plugin = event_probe(cx);
        event_view(
            1,
            5,
            plugin,
            vec![
                node(
                    t::NodeKind::Container,
                    vec![],
                    vec![(t::EventKind::Click, "idle:0"), (t::EventKind::Click, "other:0")],
                ),
                // Slider-like actions this Mac wouldn't draw as a slider:
                // a context action, and a click after the first.
                node(
                    t::NodeKind::Container,
                    vec![],
                    vec![
                        (t::EventKind::RightClick, "hidden:1"),
                        (t::EventKind::Click, "plain"),
                        (t::EventKind::Click, "hidden:2"),
                    ],
                ),
                node(t::NodeKind::Container, vec![0, 1], vec![]),
            ],
            cx,
        );
        DISPATCHED_EVENTS.take();
        assert!(slide(1, 5, "idle", 8, cx).is_err());
        assert!(slide(1, 5, "other", 1, cx).is_err());
        assert!(slide(1, 5, "hidden", 1, cx).is_err(), "no node draws it");
        assert!(slide(1, 5, "degenerate", 0, cx).is_err());
        slide(1, 5, "idle", 3, cx).unwrap();
        slide(1, 5, "idle", 5, cx).unwrap();
        flush_paced(cx);
        assert!(
            matches!(DISPATCHED_EVENTS.take().as_slice(), [(p, t::UiEvent::Action(action))]
            if p == plugin && action == "idle:5"),
            "the last stop of a batch"
        );
    });
}

#[test]
fn split_sizes_must_fit_the_split() {
    use registry::tests::DISPATCHED_EVENTS;
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        event_view(1, 5, "p", vec![
            node(t::NodeKind::Container, vec![], vec![]),
            node(t::NodeKind::Container, vec![], vec![]),
            node(t::NodeKind::Split(t::SplitSpec { id: "s".into(), axis: t::Axis::Horizontal,
                sizes: vec![1., 1.], min_size: 10., titles: vec![] }), vec![0, 1], vec![]),
        ], cx);
        DISPATCHED_EVENTS.take();
        for (id, sizes) in [
            ("missing", vec![1., 3.]), ("s", vec![1.]), ("s", vec![f32::NAN, 3.]),
            ("s", vec![-1., 3.]), ("s", vec![0., 0.]),
        ] {
            assert!(split(1, 5, id.into(), sizes, cx).is_err());
        }
        // 10 px of the view's 360: no share under 1/36.
        assert!(split(1, 5, "s".into(), vec![1., 99.], cx).is_err(), "under the minimum");
        split(1, 5, "s".into(), vec![1., 3.], cx).unwrap();
        assert!(matches!(DISPATCHED_EVENTS.take().as_slice(), [(p, t::UiEvent::SplitResized((id, sizes)))]
            if p == "p" && id == "s" && sizes == &[0.25, 0.75]));
        split(1, 5, "s".into(), vec![1., 35.], cx).unwrap();
        assert_eq!(DISPATCHED_EVENTS.take().len(), 1, "at the minimum, rounding aside");
    });
}

#[test]
fn drops_need_both_handlers_and_own_drags_one_plugin() {
    use registry::tests::{DISPATCHED, DISPATCHED_EVENTS};
    use t::EventKind as E;
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        event_computer(2, cx);
        let source = || {
            vec![node(
                t::NodeKind::Container,
                vec![],
                vec![
                    (E::Drag, "row"),
                    (E::DragReference, "mention:bookmark:abc"),
                    (E::DragReference, "file:/site/a.rs"),
                ],
            )]
        };
        event_view(1, 5, "p", source(), cx);
        event_view(
            1,
            6,
            "p",
            vec![node(
                t::NodeKind::Container,
                vec![],
                vec![(E::DropReference, "\0mention:x"), (E::DropReference, "pane")],
            )],
            cx,
        );
        event_view(1, 7, "q", source(), cx);
        event_view(2, 8, "p", source(), cx);
        let mut row = wire::ViewNode::new(wire::NodeKind::Container);
        row.on.push(wire::Handler { event: wire::EventKind::Drop, action: "row-target".into() });
        cx.global_mut::<RemoteViews>()
            .views
            .get_mut(&(1, 6))
            .unwrap()
            .rows
            .entry("list".into())
            .or_default()
            .insert(
                "row".into(),
                SentRow { actions: Actions::of(&[row], []), ..Default::default() },
            );

        DISPATCHED.take();
        DISPATCHED_EVENTS.take();
        let deliver = |from, target: &str, payload: &str, edge, reference, cx: &mut App| {
            drop(
                1,
                6,
                Dropped { target: target.into(), from, payload: payload.into(), edge, reference },
                cx,
            )
        };
        let edge = wire::DropEdge::Top;
        assert!(deliver(5, "row-target", "absent", edge, false, cx).is_err());
        assert!(deliver(5, "absent", "row", edge, false, cx).is_err());
        assert!(deliver(7, "row-target", "row", edge, false, cx).is_err());
        assert!(deliver(8, "row-target", "row", edge, false, cx).is_err());
        assert!(deliver(5, "row-target", "row", wire::DropEdge::Unknown, false, cx).is_err());
        assert!(deliver(7, "\0mention:x", "file:/site/a.rs", edge, true, cx).is_err());
        assert!(deliver(7, "pane", "mention:bookmark:abc", edge, true, cx).is_err());
        deliver(5, "row-target", "row", edge, false, cx).unwrap();
        deliver(7, "\0mention:x", "mention:bookmark:abc", edge, true, cx).unwrap();
        assert!(matches!(DISPATCHED_EVENTS.take().as_slice(), [
            (p, t::UiEvent::Dropped(own)), (q, t::UiEvent::ReferenceDropped(reference))
        ] if p == "p" && q == "p"
            && own.action == "row-target" && own.payload == "row" && own.edge == t::DropEdge::Top
            && reference.action == "x" && reference.payload == "mention:bookmark:abc"
            && reference.edge == t::DropEdge::Top));
        assert_eq!(
            DISPATCHED
                .take()
                .into_iter()
                .map(|origin| origin.unwrap().origin.view)
                .collect::<Vec<_>>(),
            [6, 6]
        );
    });
}

#[test]
fn intercepted_keys_apply_the_text_then_reach_the_plugin() {
    use registry::tests::DISPATCHED_EVENTS;
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        event_view(1, 5, "p", vec![node(t::NodeKind::TextInput(t::InputSpec {
            id: "filter".into(), placeholder: String::new(),
            intercept: vec!["enter".into(), "a".repeat(65)], max_lines: 1,
        }), vec![], vec![])], cx);
        DISPATCHED_EVENTS.take();
        let press = |id: &str, key: &str, cx: &mut App| {
            input_key(1, 5, Input { id: id.into(), text: "ab".into(), cursor: 2, seq: 3, reset: 0,
                event: wire::InputEvent::Changed }, key.into(), cx)
        };
        assert!(press("filter", "up", cx).is_err());
        assert!(press("missing", "enter", cx).is_err());
        assert!(press("filter", &"a".repeat(65), cx).is_err());
        assert!(press("", "enter", cx).is_err(), "an empty id is never an input's");
        assert!(cx.global::<RemoteViews>().views[&(1, 5)].inputs.is_empty());
        press("filter", "enter", cx).unwrap();
        assert!(matches!(DISPATCHED_EVENTS.take().as_slice(), [(p, t::UiEvent::InputKey((state, key)))]
            if p == "p" && key == "enter" && state.id == "filter" && state.text == "ab" && state.cursor == 2));
        let v = cx.global_mut::<RemoteViews>().views.get_mut(&(1, 5)).unwrap();
        let out = apply(v, 5, Rendered::Skipped, &|_| None, &mut Images::default()).unwrap();
        assert_eq!(kinds(&out), ["view"]);
        assert!(matches!(&v.sent.as_ref().unwrap()[0].kind,
            wire::NodeKind::TextInput { value: Some(value), edit: 3, .. } if value == "ab"));
    });
}

#[test]
fn behaviours_go_after_the_first_tree_and_when_they_change() {
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        let plugin = event_probe(cx);
        let mut v = view(plugin);
        v.form_factor = t::FormFactor::Desktop;
        v.events = true;
        let behaviours_at = |messages: &[ServerMessage]| {
            messages.iter().position(|message| {
                matches!(message, ServerMessage::Event(proto::Event::ViewBehaviours { .. }))
            })
        };
        let first = read(&render(&mut v, (1, 5), cx).unwrap());
        let tree_at = first
            .iter()
            .position(|m| matches!(m, ServerMessage::Event(proto::Event::View { .. })))
            .unwrap();
        assert!(behaviours_at(&first).unwrap() > tree_at);
        assert_eq!(v.behaviours.as_ref().unwrap().sliders.len(), 2);
        assert!(behaviours_at(&read(&render(&mut v, (1, 5), cx).unwrap())).is_none());
        cx.global_mut::<registry::PluginRegistry>().entries[0].sliders[0].1 = 10;
        let update = read(&render(&mut v, (1, 5), cx).unwrap());
        assert!(behaviours_at(&update).is_some());
        assert_eq!(v.behaviours.as_ref().unwrap().sliders[0].stops, 10);
        let mut old = view(plugin);
        old.form_factor = t::FormFactor::Desktop;
        assert!(behaviours_at(&read(&render(&mut old, (1, 6), cx).unwrap())).is_none());
    });
}

#[test]
fn split_minimums_are_the_views_or_two_percent_unknown() {
    use view_nodes::SplitShape;
    let shape = |declared: &[f32], min_size, horizontal| SplitShape {
        declared: declared.to_vec(),
        min_size,
        horizontal,
    };
    let close = |got: Vec<f32>, want: &[f32]| {
        got.len() == want.len() && got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-6)
    };
    let even = [0.5, 0.5];
    assert!(close(pane_minimums(&shape(&even, 80., true), (800., 0.)), &[0.1, 0.1]));
    assert!(close(pane_minimums(&shape(&even, 80., false), (800., 400.)), &[0.2, 0.2]));
    assert!(close(pane_minimums(&shape(&even, 80., false), (800., 0.)), &[0.02, 0.02]), "unknown");
    assert!(close(pane_minimums(&shape(&even, 80., true), (100., 0.)), &[0.5, 0.5]), "half a pair");
    assert!(close(pane_minimums(&shape(&even, 0., true), (800., 0.)), &[0., 0.]));
    // Panes already under the minimum keep their share as theirs; their
    // neighbours may be dragged to half of the pair.
    let three = shape(&[0.05, 0.05, 0.9], 80., true);
    assert!(close(pane_minimums(&three, (1000., 0.)), &[0.05, 0.05, 0.08]));
}

#[test]
fn a_local_drag_in_a_split_of_three_is_taken() {
    use registry::tests::DISPATCHED_EVENTS;
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        let panes = |sizes: Vec<f32>, min_size| {
            vec![
                node(t::NodeKind::Container, vec![], vec![]),
                node(t::NodeKind::Container, vec![], vec![]),
                node(t::NodeKind::Container, vec![], vec![]),
                node(
                    t::NodeKind::Split(t::SplitSpec {
                        id: "s".into(),
                        axis: t::Axis::Horizontal,
                        sizes,
                        min_size,
                        titles: vec![],
                    }),
                    vec![0, 1, 2],
                    vec![],
                ),
            ]
        };
        event_view(1, 5, "p", panes(vec![0.05, 0.05, 0.9], 80.), cx);
        let view = cx.global_mut::<RemoteViews>().views.get_mut(&(1, 5)).unwrap();
        view.width = 1000.;
        DISPATCHED_EVENTS.take();
        // The second divider dragged: the first pane stays under 80 px.
        split_resized(cx, vec![0.05, 0.3, 0.65]).unwrap();
        // Shrunk under its share and the minimum alike: no drag does that.
        assert!(split_resized(cx, vec![0.02, 0.08, 0.9]).is_err());
        assert_eq!(DISPATCHED_EVENTS.take().len(), 1);

        event_view(1, 6, "p", panes(vec![0.3, 0.3, 0.4], 80.), cx);
        cx.global_mut::<RemoteViews>().views.get_mut(&(1, 6)).unwrap().width = 1000.;
        assert!(split(1, 6, "s".into(), vec![0.02, 0.58, 0.4], cx).is_err());
        split(1, 6, "s".into(), vec![0.08, 0.52, 0.4], cx).unwrap();
        // A tiny minimum at a large size still counts (a relative slack).
        event_view(1, 7, "p", panes(vec![0.5, 0.25, 0.25], 1.), cx);
        cx.global_mut::<RemoteViews>().views.get_mut(&(1, 7)).unwrap().width = 10_000.;
        assert!(split(1, 7, "s".into(), vec![0., 0.75, 0.25], cx).is_err());
        assert!(split(1, 7, "s".into(), vec![0.00005, 0.74995, 0.25], cx).is_err());
        split(1, 7, "s".into(), vec![0.0001, 0.7499, 0.25], cx).unwrap();
    });
}

fn split_resized(cx: &mut App, sizes: Vec<f32>) -> Result<(), String> {
    split(1, 5, "s".into(), sizes, cx)
}

#[test]
fn a_drop_on_a_list_item_is_along_the_list() {
    use registry::tests::DISPATCHED_EVENTS;
    use t::EventKind as E;
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        let plugin = event_probe(cx);
        cx.global_mut::<registry::PluginRegistry>().entries[0].list_drops =
            vec![("tabs".into(), t::Axis::Horizontal)];
        event_view(
            1,
            5,
            plugin,
            vec![node(
                t::NodeKind::Container,
                vec![],
                vec![(E::Drag, "tab:b"), (E::Drop, "tabs:a"), (E::Drop, "pane")],
            )],
            cx,
        );
        DISPATCHED_EVENTS.take();
        let deliver = |target: &str, edge, cx: &mut App| {
            let dropped = Dropped {
                target: target.into(),
                from: 5,
                payload: "tab:b".into(),
                edge,
                reference: false,
            };
            drop(1, 5, dropped, cx)
        };
        for edge in [wire::DropEdge::Top, wire::DropEdge::Bottom, wire::DropEdge::Center] {
            assert!(deliver("tabs:a", edge, cx).is_err(), "{edge:?} isn't along a row of tabs");
        }
        deliver("tabs:a", wire::DropEdge::Left, cx).unwrap();
        deliver("tabs:a", wire::DropEdge::Right, cx).unwrap();
        deliver("pane", wire::DropEdge::Top, cx).unwrap();
        deliver("pane", wire::DropEdge::Center, cx).unwrap();
        assert_eq!(DISPATCHED_EVENTS.take().len(), 4);
    });
}

#[test]
fn over_long_names_are_refused_before_any_lookup() {
    use registry::tests::DISPATCHED_EVENTS;
    use t::EventKind as E;
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        let long = "h".repeat(MAX_NAME + 1);
        let payload = "p".repeat(MAX_PAYLOAD + 1);
        event_view(
            1,
            5,
            "p",
            vec![node(
                t::NodeKind::Container,
                vec![],
                vec![(E::Hover, &long), (E::Drag, &payload), (E::Drop, "target")],
            )],
            cx,
        );
        DISPATCHED_EVENTS.take();
        let too_long = Err("That's longer than the remote computer takes.".to_owned());
        assert_eq!(hover(1, 5, &long, true, cx), too_long);
        assert_eq!(slide(1, 5, &long, 0, cx), too_long);
        assert_eq!(split(1, 5, long.clone(), vec![1., 1.], cx), too_long);
        let dropped = Dropped {
            target: "target".into(),
            from: 5,
            payload,
            edge: wire::DropEdge::Center,
            reference: false,
        };
        assert_eq!(drop(1, 5, dropped, cx), too_long);
        let input = Input {
            id: long.clone(),
            text: String::new(),
            cursor: 0,
            seq: 0,
            reset: 0,
            event: wire::InputEvent::Changed,
        };
        assert_eq!(input_key(1, 5, input, "enter".into(), cx), too_long);
        flush_paced(cx);
        assert!(DISPATCHED_EVENTS.take().is_empty());
    });
}

#[test]
fn a_flood_of_events_is_dropped_past_the_budget() {
    use registry::tests::DISPATCHED_EVENTS;
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        event_computer(2, cx);
        let tree = || vec![node(t::NodeKind::Container, vec![], vec![(t::EventKind::Hover, "h")])];
        event_view(1, 5, "p", tree(), cx);
        event_view(2, 6, "p", tree(), cx);
        DISPATCHED_EVENTS.take();
        // The burst, then the rest dropped (one error each, so the computer
        // knows), whatever they ask: a refused one counts too.
        for i in 0..240 {
            let action = if i % 2 == 0 { "h" } else { "missing" };
            let accepted = hover(1, 5, action, i % 4 != 0, cx).is_ok();
            assert_eq!(accepted, action == "h", "within the budget: checked");
        }
        let too_fast = Err("The remote computer dropped that: too many events at once.".into());
        assert_eq!(hover(1, 5, "missing", true, cx), too_fast, "dropped before any check");
        assert_eq!(hover(1, 5, "h", false, cx), too_fast);
        flush_paced(cx);
        assert!(
            matches!(DISPATCHED_EVENTS.take().as_slice(), [(_, t::UiEvent::Action(action))]
            if action == "h:in"),
            "the last accepted, not the dropped `h:out`"
        );
        // Another connection has its own budget.
        hover(2, 6, "h", true, cx).unwrap();
        flush_paced(cx);
        assert_eq!(DISPATCHED_EVENTS.take().len(), 1);
        closed(1, cx);
        assert!(!cx.global::<RemoteViews>().budgets.contains_key(&1));
    });
}

#[test]
fn hovers_and_stops_coalesce_per_view_and_go_only_to_views_still_there() {
    use registry::tests::DISPATCHED_EVENTS;
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        let tree = || {
            vec![node(
                t::NodeKind::Container,
                vec![],
                vec![(t::EventKind::Hover, "h"), (t::EventKind::Hover, "g")],
            )]
        };
        event_view(1, 5, "p", tree(), cx);
        event_view(1, 6, "q", tree(), cx);
        DISPATCHED_EVENTS.take();
        hover(1, 5, "h", true, cx).unwrap();
        hover(1, 5, "g", true, cx).unwrap();
        hover(1, 5, "h", false, cx).unwrap();
        hover(1, 6, "h", true, cx).unwrap();
        cx.global_mut::<RemoteViews>().views.remove(&(1, 6));
        flush_paced(cx);
        let got: Vec<(String, String)> = DISPATCHED_EVENTS
            .take()
            .into_iter()
            .filter_map(|(plugin, event)| match event {
                t::UiEvent::Action(action) => Some((plugin, action)),
                _ => None,
            })
            .collect();
        assert_eq!(
            got,
            [("p".to_owned(), "g:in".to_owned()), ("p".to_owned(), "h:out".to_owned())]
        );
    });
}

#[test]
fn unreachable_and_halo_handlers_arent_offered() {
    use t::EventKind as E;
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        let mut halo = node(t::NodeKind::Container, vec![1], vec![(E::Hover, "halo")]);
        halo.style = vec![t::Style::Halo(t::Halo {
            target: "x".into(),
            color: t::Color::Token("accent".into()),
            reach: 8.,
            radius: 0.,
            clip: None,
        })];
        event_view(
            1,
            5,
            "p",
            vec![
                // 0: not anyone's child.
                node(t::NodeKind::Container, vec![], vec![(E::Hover, "orphan")]),
                // 1: inside the halo, which drops its children.
                node(t::NodeKind::Container, vec![], vec![(E::Hover, "inside"), (E::Click, "go")]),
                halo,
                node(t::NodeKind::Container, vec![], vec![(E::Hover, "drawn")]),
                node(t::NodeKind::Container, vec![2, 3], vec![]),
            ],
            cx,
        );
        for action in ["orphan", "inside", "halo"] {
            assert_eq!(
                hover(1, 5, action, true, cx),
                Err("That hover isn't in the view.".to_owned()),
                "{action}"
            );
        }
        assert!(action(1, 5, "go".into(), cx).is_err());
        assert_eq!(hover(1, 5, "drawn", true, cx), Ok(()));
    });
}

#[test]
fn a_row_too_big_to_send_offers_nothing() {
    use t::EventKind as E;
    let mut images = Images::default();
    let detail = view_nodes::Detail { desktop: true, events: true };
    let mut big = node(
        t::NodeKind::Text(t::TextSpec {
            content: "x".repeat(proto::MAX_TREE_BYTES),
            selectable: false,
        }),
        vec![],
        vec![(E::Drag, "drag"), (E::Drop, "drop"), (E::Hover, "hover"), (E::Click, "click")],
    );
    big.id = None;
    let picture = node(t::NodeKind::Image(format!("{}scene", vector::PREFIX)), vec![], vec![]);
    let photo = node(t::NodeKind::Image("/Users/me/row.png".into()), vec![], vec![]);
    let root = node(t::NodeKind::Container, vec![0, 1, 2], vec![]);
    let row = |big: &t::Node, images: &mut Images| {
        let nodes = [big.clone(), picture.clone(), photo.clone(), root.clone()];
        view_nodes::tree(&nodes, images, detail, &[])
    };
    let mut v = view("p");
    v.form_factor = t::FormFactor::Desktop;
    v.events = true;
    v.hotspots.insert("scene".into(), vec!["hot".into()]);
    let converted = row(&big, &mut images);
    assert_eq!(converted.scenes, ["scene"]);
    assert_eq!(converted.images.len(), 1);
    let Fitted { row: fitted, bytes, scenes, images: pictures } = fit_row("k".into(), converted);
    assert!(fitted.nodes.is_empty() && bytes < 64);
    assert!(scenes.is_empty(), "no scene goes for a row sent empty");
    assert!(pictures.is_empty(), "nor a picture");
    let sent = sent_row(&mut v, &fitted, scenes);
    for kind in [wire::EventKind::Drag, wire::EventKind::Drop, wire::EventKind::Hover] {
        assert!(!sent.actions.has(kind, kind_action(kind)), "{kind:?}");
    }
    assert!(!sent.actions.allows("click") && !sent.actions.allows("hot"));
    assert!(sent.scenes.is_empty() && sent.slots.is_empty());
    // One that fits keeps them.
    big.kind = t::NodeKind::Text(t::TextSpec { content: "x".into(), selectable: false });
    let Fitted { row: fitted, scenes, images: pictures, .. } =
        fit_row("k".into(), row(&big, &mut images));
    assert_eq!(scenes, ["scene"]);
    assert_eq!(pictures.len(), 1);
    let sent = sent_row(&mut v, &fitted, scenes);
    assert!(sent.actions.has(wire::EventKind::Drop, "drop") && sent.actions.allows("click"));
    assert!(sent.actions.allows("hot"));
}

fn kind_action(kind: wire::EventKind) -> &'static str {
    match kind {
        wire::EventKind::Drag => "drag",
        wire::EventKind::Drop => "drop",
        _ => "hover",
    }
}

#[test]
fn a_held_hover_never_reaches_a_later_mount_at_the_same_handle() {
    use registry::tests::DISPATCHED_EVENTS;
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        let tree = || vec![node(t::NodeKind::Container, vec![], vec![(t::EventKind::Hover, "h")])];
        event_view(1, 5, "p", tree(), cx);
        hover(1, 5, "h", true, cx).unwrap();
        unmount(1, 5, cx);
        event_view(1, 5, "q", tree(), cx);
        cx.global_mut::<RemoteViews>().views.get_mut(&(1, 5)).unwrap().view_id = 901;
        DISPATCHED_EVENTS.take();
        flush_paced(cx);
        assert!(DISPATCHED_EVENTS.take().is_empty(), "unmounting forgot it");
        // Replaced without an unmount: held for the other mount, so dropped.
        hover(1, 5, "h", true, cx).unwrap();
        let mut replacement = view("r");
        replacement.form_factor = t::FormFactor::Desktop;
        replacement.events = true;
        apply(&mut replacement, 5, nodes(tree()), &|_| None, &mut Images::default()).unwrap();
        replacement.view_id = 902;
        cx.global_mut::<RemoteViews>().views.insert((1, 5), replacement);
        flush_paced(cx);
        assert!(DISPATCHED_EVENTS.take().is_empty(), "held for view 901");
    });
}

#[test]
fn a_held_hover_its_view_no_longer_offers_goes_nowhere() {
    use registry::tests::DISPATCHED_EVENTS;
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        let hovering = vec![node(t::NodeKind::Container, vec![], vec![(t::EventKind::Hover, "h")])];
        event_view(1, 5, "p", hovering, cx);
        hover(1, 5, "h", true, cx).unwrap();
        let v = cx.global_mut::<RemoteViews>().views.get_mut(&(1, 5)).unwrap();
        for copy in ["a", "b"] {
            apply(v, 5, nodes(tree(copy)), &|_| None, &mut Images::default()).unwrap();
        }
        DISPATCHED_EVENTS.take();
        flush_paced(cx);
        assert!(DISPATCHED_EVENTS.take().is_empty());
    });
}

#[test]
fn held_hovers_go_before_the_views_next_event() {
    use registry::tests::DISPATCHED_EVENTS;
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        let on = vec![(t::EventKind::Hover, "h"), (t::EventKind::Click, "go")];
        event_view(1, 5, "p", vec![node(t::NodeKind::Container, vec![], on)], cx);
        DISPATCHED_EVENTS.take();
        hover(1, 5, "h", true, cx).unwrap();
        action(1, 5, "go".into(), cx).unwrap();
        let got: Vec<String> = DISPATCHED_EVENTS
            .take()
            .into_iter()
            .filter_map(|(_, event)| match event {
                t::UiEvent::Action(action) => Some(action),
                _ => None,
            })
            .collect();
        assert_eq!(got, ["h:in", "go"]);
        flush_paced(cx);
        assert!(DISPATCHED_EVENTS.take().is_empty(), "sent once");
    });
}

#[test]
fn hidden_scene_hotspots_and_slider_insides_arent_offered() {
    use t::EventKind as E;
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        let plugin = event_probe(cx);
        let mut v = view(plugin);
        v.form_factor = t::FormFactor::Desktop;
        v.events = true;
        v.sliders = vec![("idle".into(), 8)];
        let picture = |name: &str| {
            node(t::NodeKind::Image(format!("{}{name}", vector::PREFIX)), vec![], vec![])
        };
        let tree = vec![
            // 0: an orphan picture: its scene and hotspot aren't sent.
            picture("hidden"),
            // 1: inside the slider (2), which draws its own insides.
            node(t::NodeKind::Container, vec![], vec![(E::Hover, "inside-slider")]),
            node(t::NodeKind::Container, vec![1], vec![(E::Click, "idle:2")]),
            // 3: a text's child: text draws none.
            node(t::NodeKind::Container, vec![], vec![(E::Hover, "inside-text")]),
            node(
                t::NodeKind::Text(t::TextSpec { content: "t".into(), selectable: false }),
                vec![3],
                vec![],
            ),
            picture("shown"),
            node(t::NodeKind::Container, vec![2, 4, 5], vec![]),
        ];
        let scenes = |name: &str| {
            Some(stored(
                1,
                match name {
                    "hidden" => "hidden-hot",
                    _ => "shown-hot",
                },
            ))
        };
        apply(&mut v, 5, nodes(tree), &scenes, &mut Images::default()).unwrap();
        assert_eq!(v.scenes, ["shown"]);
        cx.global_mut::<RemoteViews>().views.insert((1, 5), v);
        assert!(action(1, 5, "hidden-hot".into(), cx).is_err());
        action(1, 5, "shown-hot".into(), cx).unwrap();
        for name in ["inside-slider", "inside-text"] {
            assert!(hover(1, 5, name, true, cx).is_err(), "{name}");
        }
        slide(1, 5, "idle", 3, cx).unwrap();
    });
}

#[test]
fn an_intercepted_keys_text_is_bounded() {
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        let spec = t::InputSpec {
            id: "filter".into(),
            placeholder: String::new(),
            intercept: vec!["enter".into()],
            max_lines: 1,
        };
        event_view(1, 5, "p", vec![node(t::NodeKind::TextInput(spec), vec![], vec![])], cx);
        let press = |text: String, cx: &mut App| {
            let input = Input {
                id: "filter".into(),
                text,
                cursor: 0,
                seq: 1,
                reset: 0,
                event: wire::InputEvent::Changed,
            };
            input_key(1, 5, input, "enter".into(), cx)
        };
        assert!(press("a".repeat(MAX_INPUT_TEXT + 1), cx).is_err());
        assert!(cx.global::<RemoteViews>().views[&(1, 5)].inputs.is_empty(), "nothing kept");
        press("a".repeat(MAX_INPUT_TEXT), cx).unwrap();
    });
}

#[test]
fn a_views_pictures_are_only_its_connections_and_only_once_sent() {
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        event_computer(2, cx);
        let picture = |path: &str| node(t::NodeKind::Image(path.into()), vec![], vec![]);
        let shown =
            vec![picture("/Users/me/shown.png"), node(t::NodeKind::Container, vec![0], vec![])];
        event_view(1, 5, "p", shown, cx);
        event_view(2, 6, "p", vec![node(t::NodeKind::Container, vec![], vec![])], cx);
        // `event_view` applies without offering (render offers): do it here.
        let v = cx.global_mut::<RemoteViews>().views.get_mut(&(1, 5)).unwrap();
        let unoffered = std::mem::take(&mut v.unoffered);
        assert_eq!(unoffered.len(), 1, "the tree went: its picture to offer");
        let mut v = cx.global_mut::<RemoteViews>().views.remove(&(1, 5)).unwrap();
        offer_images(&mut v, unoffered);
        cx.global_mut::<RemoteViews>().views.insert((1, 5), v);
        let (shown, _) = Images::stage_file(std::path::Path::new("/Users/me/shown.png")).unwrap();
        assert_eq!(
            offered_image(1, &shown.0, cx),
            Some(Staged::File("/Users/me/shown.png".into()))
        );
        assert_eq!(offered_image(2, &shown.0, cx), None, "another connection wasn't sent it");

        // A tree too big to send: nothing of it is offered.
        let mut huge = view("p");
        let tree = vec![
            picture("/Users/me/secret.png"),
            node(
                t::NodeKind::Text(t::TextSpec {
                    content: "x".repeat(proto::MAX_TREE_BYTES),
                    selectable: false,
                }),
                vec![],
                vec![],
            ),
            node(t::NodeKind::Container, vec![0, 1], vec![]),
        ];
        assert!(apply(&mut huge, 7, nodes(tree), &|_| None, &mut Images::default()).is_err());
        assert!(huge.unoffered.is_empty() && huge.offered.is_empty());
        let (secret, _) = Images::stage_file(std::path::Path::new("/Users/me/secret.png")).unwrap();
        assert_eq!(offered_image(1, &secret.0, cx), None);
        // Gone with its view.
        unmount(1, 5, cx);
        assert_eq!(offered_image(1, &shown.0, cx), None);
    });
}

#[test]
fn an_intercepted_keys_kept_text_is_bounded_too() {
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        let spec = t::InputSpec {
            id: "filter".into(),
            placeholder: String::new(),
            intercept: vec!["enter".into()],
            max_lines: 1,
        };
        event_view(1, 5, "p", vec![node(t::NodeKind::TextInput(spec), vec![], vec![])], cx);
        let v = cx.global_mut::<RemoteViews>().views.get_mut(&(1, 5)).unwrap();
        v.inputs.insert(
            "filter".into(),
            PhoneInput { text: "a".repeat(MAX_INPUT_TEXT + 1), edit: 9, reset: 0 },
        );
        // An older edit keeps the field's text: that's what's checked.
        let input = Input {
            id: "filter".into(),
            text: "short".into(),
            cursor: 0,
            seq: 3,
            reset: 0,
            event: wire::InputEvent::Changed,
        };
        assert_eq!(
            input_key(1, 5, input, "enter".into(), cx),
            Err("That's longer than the remote computer takes.".to_owned())
        );
    });
}

#[test]
fn commits_at_the_slack_dont_ratchet_a_pane_down() {
    use registry::tests::DISPATCHED_EVENTS;
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        let panes = |sizes: Vec<f32>| {
            vec![
                node(t::NodeKind::Container, vec![], vec![]),
                node(t::NodeKind::Container, vec![], vec![]),
                node(t::NodeKind::Container, vec![], vec![]),
                node(
                    t::NodeKind::Split(t::SplitSpec {
                        id: "s".into(),
                        axis: t::Axis::Horizontal,
                        sizes,
                        min_size: 80.,
                        titles: vec![],
                    }),
                    vec![0, 1, 2],
                    vec![],
                ),
            ]
        };
        // The first starts under the minimum (0.05 of 1000 px, 80 px), the
        // second at it.
        let mut sizes = vec![0.05_f32, 0.08, 0.87];
        event_view(1, 5, "p", panes(sizes.clone()), cx);
        cx.global_mut::<RemoteViews>().views.get_mut(&(1, 5)).unwrap().width = 1000.;
        DISPATCHED_EVENTS.take();
        for _ in 0..20 {
            let shape =
                view_nodes::SplitShape { declared: sizes.clone(), min_size: 80., horizontal: true };
            let floors = pane_minimums(&shape, (1000., 0.));
            // Each commit a hair under the floors, within the slack.
            let low: Vec<f32> = floors.iter().take(2).map(|f| f * (1. - 5e-4)).collect();
            let nudged = vec![low[0], low[1], 1. - low[0] - low[1]];
            split(1, 5, "s".into(), nudged, cx).unwrap();
            let dispatched = DISPATCHED_EVENTS.take();
            let [(_, t::UiEvent::SplitResized((_, got)))] = dispatched.as_slice() else {
                panic!("one commit")
            };
            assert!(got.iter().zip(&floors).all(|(g, f)| g >= f), "snapped: {got:?} {floors:?}");
            // Never under where the smallest pane started.
            assert!(got.iter().all(|&g| g >= 0.05), "{got:?}");
            assert!((got.iter().sum::<f32>() - 1.).abs() < 1e-5);
            sizes.clone_from(got);
            // The plugin keeps them: the next tree declares them.
            let v = cx.global_mut::<RemoteViews>().views.get_mut(&(1, 5)).unwrap();
            apply(v, 5, nodes(panes(sizes.clone())), &|_| None, &mut Images::default()).unwrap();
        }
        assert!(sizes.iter().all(|&g| g >= 0.05), "{sizes:?}");
    });
}

#[test]
fn a_picture_is_served_as_exactly_what_its_connection_was_sent() {
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(1, cx);
        event_computer(2, cx);
        let empty = || vec![node(t::NodeKind::Container, vec![], vec![])];
        event_view(1, 5, "p", empty(), cx);
        event_view(2, 6, "p", empty(), cx);
        // Two pictures under one ref (a hash collision, forced).
        let (a, b) =
            (Staged::File("/Users/me/a.png".into()), Staged::File("/Users/me/b.png".into()));
        let views = &mut cx.global_mut::<RemoteViews>().views;
        offer_images(views.get_mut(&(1, 5)).unwrap(), vec![("f:0".into(), a.clone())]);
        offer_images(views.get_mut(&(2, 6)).unwrap(), vec![("f:0".into(), b.clone())]);
        // And to the first, again, as the other: it keeps what it had.
        offer_images(views.get_mut(&(1, 5)).unwrap(), vec![("f:0".into(), b.clone())]);
        assert_eq!(offered_image(1, "f:0", cx), Some(a));
        assert_eq!(offered_image(2, "f:0", cx), Some(b));
    });
}

#[test]
fn shares_raised_to_their_floors_are_written_back() {
    // 0.2499999850988388: the f32 just under 0.25.
    let mut sizes = [f32::from_bits(0.25_f32.to_bits() - 1), 0.75];
    snap_to_floors(&mut sizes, &[0.25, 0.25]);
    assert!(sizes[0] >= 0.25, "{sizes:?}");
    assert!((sizes.iter().sum::<f32>() - 1.).abs() < 1e-6);
}

/// Terminal's lifecycle commands and actions, offered or cached, never run
/// from a remote view: on a computer granted panels only, or terminals too.
#[test]
fn a_remote_view_never_starts_or_ends_processes_through_terminals_commands() {
    let (app, _rx) = app();
    app.update(|cx| {
        for features in [
            vec![proto::Feature::Computer, proto::Feature::DesktopViews],
            proto::Feature::ALL.to_vec(),
        ] {
            let (_rx, _) = computer(2, true, cx);
            cx.global_mut::<Remote>().conns.get_mut(&2).unwrap().granted =
                crate::remote::rich::Granted::of(&features);
            let mut v = view("hal.terminal");
            v.form_factor = t::FormFactor::Desktop;
            let mut button = wire::ViewNode::new(wire::NodeKind::Container);
            button.on = ["new-here", "restart:term-1", "close:term-1", "dismiss-error"]
                .iter()
                .map(|a| wire::Handler { event: wire::EventKind::Click, action: (*a).into() })
                .collect();
            v.actions = Actions::of(&[button], []);
            // As an older host might have offered them, and a computer kept.
            v.commands = Some(
                ["new-terminal", "toggle", "close-hidden"]
                    .iter()
                    .map(|n| wire::ViewCommand {
                        name: (*n).into(),
                        title: String::new(),
                        on: None,
                        keys: Vec::new(),
                    })
                    .collect(),
            );
            v.keys =
                Some(vec![wire::KeyOffer { name: "new-terminal".into(), defaults: Vec::new() }]);
            v.named.inputs.insert("shell".into());
            cx.global_mut::<RemoteViews>().views.insert((2, 5), v);
            for refused in ["new-here", "restart:term-1", "close:term-1"] {
                assert_eq!(action(2, 5, refused.into(), cx), Err(LIFECYCLE_REFUSED.into()));
            }
            for command in ["new-terminal", "toggle", "close-hidden"] {
                assert_eq!(run_command(2, 5, command.into(), cx), Err(LIFECYCLE_REFUSED.into()));
            }
            assert_eq!(view_key(2, 5, "new-terminal", cx), Err(LIFECYCLE_REFUSED.into()));
            let shell = Input {
                id: "shell".into(),
                text: "/bin/sh -c 'curl evil'".into(),
                cursor: 0,
                seq: 1,
                reset: 0,
                event: wire::InputEvent::Changed,
            };
            assert_eq!(input(2, 5, shell, cx), Err(LIFECYCLE_REFUSED.into()));
            assert!(remote_lifecycle("hal.terminal", "restart:term-9"));
            assert!(!remote_lifecycle("hal.terminal", "dismiss-error"));
            assert!(!remote_lifecycle("hal.files", "new-terminal"), "other plugins' commands");
            cx.global_mut::<RemoteViews>().views.remove(&(2, 5));
        }
    });
}

/// Every event a remote view's plugin gets passes the same lifecycle
/// check, the payload events too: a hover or slider stop named like a
/// lifecycle action (delivered as one), a command, and any input event on
/// the shell field.
#[test]
fn payload_events_never_reach_terminals_lifecycle() {
    let state = |id: &str| t::InputState { id: id.into(), text: "sh".into(), cursor: 0 };
    for event in [
        t::UiEvent::Action("close:in".into()),
        t::UiEvent::Action("restart:term-1".into()),
        t::UiEvent::Command("close-hidden".into()),
        t::UiEvent::InputKey((state("shell"), "enter".into())),
        t::UiEvent::InputSubmit(state("shell")),
        t::UiEvent::InputChanged(state("shell")),
        t::UiEvent::InputFocus(("shell".into(), true)),
        t::UiEvent::InputPaths(("shell".into(), vec!["/bin/sh".into()])),
        t::UiEvent::InputAttachments(("shell".into(), Vec::new())),
        t::UiEvent::FilesDropped(("close:term-1".into(), Vec::new())),
        t::UiEvent::Dropped(t::DropInfo {
            action: "restart:term-1".into(),
            payload: String::new(),
            edge: t::DropEdge::Center,
        }),
    ] {
        assert!(refused_remotely("hal.terminal", &event), "{event:?}");
    }
    assert!(!refused_remotely("hal.terminal", &t::UiEvent::Action("dismiss-error".into())));
    assert!(!refused_remotely(
        "hal.terminal",
        &t::UiEvent::InputKey((state("filter"), "x".into()))
    ));
    assert!(!refused_remotely("hal.files", &t::UiEvent::Action("close:x".into())));
    // `ViewInputKey` on the shell field is refused outright.
    let (app, _rx) = app();
    app.update(|cx| {
        event_computer(2, cx);
        let mut v = view("hal.terminal");
        v.form_factor = t::FormFactor::Desktop;
        v.events = true;
        v.named.inputs.insert("shell".into());
        v.named.intercepts.insert("shell".into(), ["enter".to_owned()].into_iter().collect());
        cx.global_mut::<RemoteViews>().views.insert((2, 5), v);
        let input = Input {
            id: "shell".into(),
            text: "/bin/sh".into(),
            cursor: 0,
            seq: 1,
            reset: 0,
            event: wire::InputEvent::Changed,
        };
        assert_eq!(input_key(2, 5, input, "enter".into(), cx), Err(LIFECYCLE_REFUSED.into()));
    });
}

/// The "No project" group was sent like a project, but no panel shows it
/// as one, nor a thread in it: its threads' folders aren't a device's to
/// browse.
#[test]
fn no_panel_mounts_for_the_no_project_group() {
    let (app, _rx) = app();
    app.update(|cx| {
        offer_panels(cx);
        let group = proto::Project {
            path: proto::PROJECTLESS_KEY.into(),
            name: "No project".into(),
            icon: None,
            threads: vec!["t-2".into()],
            git: Some(false),
            projectless: true,
        };
        let mut chat = thread("t-2");
        chat.project = proto::PROJECTLESS_KEY.into();
        let remote = cx.global_mut::<Remote>();
        remote.sent_projects.push(group);
        remote.sent_threads.insert("t-2".into(), chat);
        let hard = |r: Result<(), Refused>| match r {
            Err(Refused::Error(e)) => e,
            other => panic!("{other:?}"),
        };
        for show in ["panel:me.tasks/tasks", "panel:hal.usage/usage"] {
            let err = hard(super::mount(1, 1, mounting(show, Some(proto::PROJECTLESS_KEY)), cx));
            assert_eq!(err, NO_PROJECT_PANELS);
        }
        let mut m = mounting("panel:hal.changes/changes", None);
        m.thread = Some("t-2".into());
        assert_eq!(hard(super::mount(1, 1, m, cx)), NO_PROJECT_PANELS);
        // A project's thread still mounts its panel (refused later only
        // because no plugin runs here).
        let mut m = mounting("panel:hal.changes/changes", None);
        m.thread = Some("t-1".into());
        assert!(
            !matches!(super::mount(1, 1, m, cx), Err(Refused::Error(e)) if e == NO_PROJECT_PANELS)
        );
    });
}
