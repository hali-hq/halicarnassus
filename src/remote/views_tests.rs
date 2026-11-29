//! Remote views with a fake connection: trees and scenes as the phone gets
//! them, re-renders, a plugin that stops, forged actions, and effects routed
//! to the phone. The plugin's side is played by hand ([`Rendered`]): the
//! end-to-end run with a real plugin is on a test instance.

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
        rendered: None,
        nodes: None,
        sent: None,
        rev: 0,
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
        let kept = phone_effects(
            1,
            vec![
                Effect::Copy("graph TD".into()),
                Effect::OpenModal("p/x".into(), "{}".into()),
                Effect::Open("thread:t".into(), t::Placement::Auto),
                Effect::FocusView(3),
                Effect::RequestRender,
                Effect::SetTimer(2000, "uncopy".into()),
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
        vec![serde_json::json!({"message": "event", "event": "copy_text", "text": "graph TD"})]
    );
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
            super::mount(1, handle, show, String::new(), (1., 0.), proto::FormFactor::Phone, cx)
        };
        assert!(mount("nonsense", 1, cx).unwrap_err().contains("isn't a reference"));
        assert!(mount("panel:hal.nope/x", 1, cx).unwrap_err().contains("No panel"));
        for handle in 0..proto::MAX_VIEWS as u64 {
            cx.global_mut::<RemoteViews>().views.insert((1, handle), view("p"));
        }
        assert!(mount("panel:p/fence", 999, cx).unwrap_err().contains("at once"));
        assert!(mount("panel:p/fence", 3, cx).unwrap_err().contains("already"));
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
