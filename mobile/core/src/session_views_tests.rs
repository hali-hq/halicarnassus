//! Plugin views through the session: mounting, trees and scenes, the theme,
//! actions, reconnects, the catalog and phone-bound effects.

use hal_remote_proto::view::{Color, Handler, NodeKind, VectorFit, VectorScene, VectorShape};
use hal_remote_proto::view::{EventKind, VectorHotspot};
use hal_remote_proto::{Catalog, FenceClaim as WireClaim, ViewNode};

use super::*;
use crate::{MdBlock, UiColor, UiKind, UiShape};

fn diagrams() -> Catalog {
    Catalog {
        fences: vec![WireClaim {
            language: "mermaid".into(),
            plugin: "hal.diagrams".into(),
            panel: "fence".into(),
        }],
    }
}

/// A tree: a box with a copy button and the scene `d`.
fn nodes() -> Vec<ViewNode> {
    let mut copy = ViewNode::new(NodeKind::Icon("copy".into()));
    copy.on = vec![Handler { event: EventKind::Click, action: "copy".into() }];
    let scene = ViewNode::new(NodeKind::Vector("d".into()));
    let mut root = ViewNode::new(NodeKind::Container);
    root.children = vec![0, 1];
    vec![copy, scene, root]
}

fn scene(color: &str) -> VectorScene {
    VectorScene {
        width: 10.0,
        height: 10.0,
        fit: VectorFit::Contain,
        shapes: vec![
            VectorShape::Circle(hal_remote_proto::view::VectorCircle {
                x: 1.0,
                y: 1.0,
                radius: 1.0,
                paint: hal_remote_proto::view::VectorPaint {
                    fill: Some(Color::Token(color.into())),
                    stroke: None,
                    stroke_width: 0.0,
                    dash: None,
                },
            }),
            VectorShape::Hotspot(VectorHotspot {
                x: 0.0,
                y: 0.0,
                w: 5.0,
                h: 5.0,
                radius: 0.0,
                action: "node:A".into(),
                tooltip: String::new(),
            }),
        ],
    }
}

fn theme() -> Theme {
    Theme::new([("text".to_owned(), 0x1111_11ff), ("accent".to_owned(), 0xaa00_00ff)].into(), true)
}

#[test]
fn a_mounted_view_gets_its_tree_and_scenes_once() {
    let mut s = session();
    let mut mac = connected(&mut s);
    s.set_theme(theme());
    let view = s.mount_view("panel:hal.diagrams/fence".into(), "{}".into(), 360.0, 0.0);
    let sent = mac.read(&s.take_effects());
    assert_eq!(
        sent[0].1,
        json!({"request": "mount_view", "view": view, "show": "panel:hal.diagrams/fence",
               "props": "{}", "width": 360.0, "height": 0.0, "form_factor": "phone"})
    );
    mac.reply(&mut s, sent[0].0, Response::Done);
    let plugin = "hal.diagrams".to_owned();
    mac.event(
        &mut s,
        Event::Scene {
            plugin: plugin.clone(),
            name: "d".into(),
            version: 1,
            scene: scene("accent"),
        },
    );
    mac.event(&mut s, Event::View { view, rev: 1, plugin: plugin.clone(), nodes: nodes() });
    let changes = s.take_changes();
    assert_eq!(changes.scenes.len(), 1);
    assert_eq!(changes.scenes[0].key, "hal.diagrams/d@1");
    let UiShape::Circle { paint, .. } = &changes.scenes[0].shapes[0] else { panic!() };
    assert_eq!(paint.fill, Some(UiColor::Rgba { rgba: 0xaa00_00ff }));
    let [ViewUpdate::Tree { tree }] = &changes.views[..] else { panic!("{:?}", changes.views) };
    assert_eq!((tree.view, tree.rev), (view, 1));
    let root = &tree.nodes[tree.root as usize];
    let copy = &tree.nodes[root.children[0] as usize];
    assert_eq!(copy.on_tap.as_deref(), Some("copy"));
    let vector = &tree.nodes[root.children[1] as usize];
    assert_eq!(vector.kind, UiKind::Vector { scene: "hal.diagrams/d@1".into() });

    // A new tree naming the same scene doesn't send the scene again.
    mac.event(&mut s, Event::View { view, rev: 2, plugin: plugin.clone(), nodes: nodes() });
    let changes = s.take_changes();
    assert!(changes.scenes.is_empty());
    assert_eq!(changes.views.len(), 1);

    // A new version of the scene: the scene and the tree naming its new key.
    mac.event(
        &mut s,
        Event::Scene { plugin: plugin.clone(), name: "d".into(), version: 2, scene: scene("text") },
    );
    let changes = s.take_changes();
    assert_eq!(changes.scenes[0].key, "hal.diagrams/d@2");
    let [ViewUpdate::Tree { tree }] = &changes.views[..] else { panic!() };
    assert!(
        tree.nodes.iter().any(|n| n.kind == UiKind::Vector { scene: "hal.diagrams/d@2".into() })
    );

    // A new theme: everything again, in its colors.
    s.set_theme(Theme::new([("text".to_owned(), 0x2222_22ff)].into(), false));
    let changes = s.take_changes();
    assert_eq!(changes.views.len(), 1);
    let UiShape::Circle { paint, .. } = &changes.scenes[0].shapes[0] else { panic!() };
    assert_eq!(paint.fill, Some(UiColor::Rgba { rgba: 0x2222_22ff }));

    // An action names the tree it came from.
    s.view_action(view, "node:A".into());
    let sent = mac.read(&s.take_effects());
    assert_eq!(
        sent[0].1,
        json!({"request": "view_action", "view": view, "rev": 2, "action": "node:A"})
    );

    // Unmounted: the Mac hears, its trees are ignored, its scenes dropped.
    s.unmount_view(view);
    let sent = mac.read(&s.take_effects());
    assert_eq!(sent[0].1, json!({"request": "unmount_view", "view": view}));
    mac.event(&mut s, Event::View { view, rev: 3, plugin, nodes: nodes() });
    let changes = s.take_changes();
    assert!(changes.views.is_empty() && changes.scenes.is_empty());
    assert!(s.mounted().take().finish().1.is_empty());
}

#[test]
fn views_mount_again_after_a_reconnect_and_go_when_refused() {
    let mut s = session();
    // Mounted while offline: it goes once connected.
    s.set_server(paths(), device());
    let conn = opened(&s.take_effects());
    let view = s.mount_view("panel:a/b".into(), String::new(), 100.0, 50.0);
    let other = s.mount_view("panel:old/x".into(), String::new(), 100.0, 50.0);
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    let mounts = mac.read(&effects);
    assert_eq!(mounts.len(), 2, "{mounts:?}");
    assert_eq!(mounts[0].1["view"], view);
    // An older Mac doesn't know the request: that view goes.
    mac.error(&mut s, mounts[1].0, "This Mac doesn't know that request");
    let changes = s.take_changes();
    assert_eq!(
        changes.views,
        vec![ViewUpdate::Gone { view: other, reason: "This Mac doesn't know that request".into() }]
    );
    mac.event(&mut s, Event::View { view, rev: 1, plugin: "a".into(), nodes: nodes() });
    s.take_changes();

    // Lost and back: mounted again, at its latest size.
    s.resize_view(view, 200.0, 0.0);
    mac.read(&s.take_effects());
    let conn = reconnect(&mut s, mac.conn);
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    let mounts = mac.read(&effects);
    assert_eq!(mounts.len(), 1);
    assert_eq!(mounts[0].1["width"], 200.0);
    assert!(s.take_changes().views.is_empty(), "the old tree stays until the new one");

    // The Mac ends it.
    mac.event(&mut s, Event::ViewGone { view, reason: "The plugin stopped".into() });
    let changes = s.take_changes();
    assert_eq!(changes.views, vec![ViewUpdate::Gone { view, reason: "The plugin stopped".into() }]);
    s.view_action(view, "copy".into());
    assert!(mac.read(&s.take_effects()).is_empty(), "no actions for a view that's gone");
}

#[test]
fn forgetting_the_mac_ends_every_view() {
    let mut s = session();
    let _mac = connected(&mut s);
    let view = s.mount_view("panel:a/b".into(), String::new(), 1.0, 0.0);
    s.take_changes();
    s.forget();
    let changes = s.take_changes();
    assert!(matches!(&changes.views[..], [ViewUpdate::Gone { view: v, .. }] if *v == view));
}

#[test]
fn the_catalog_marks_closed_fences_in_open_transcripts() {
    let mut s = session();
    let mut mac = connected(&mut s);
    s.open_thread("t".into());
    let open = mac.read(&s.take_effects());
    let text = "```mermaid\ngraph TD\n```\n\n```mermaid\ngraph";
    let transcript = proto::Transcript {
        thread: "t".into(),
        items: vec![assistant(1, 0, text, true)],
        earlier: 0,
    };
    mac.reply(&mut s, open[0].0, Response::Transcript(transcript));
    let fences = |changes: &Changes| -> Vec<Option<crate::FenceMount>> {
        let ItemBody::Assistant { blocks, .. } = &changes.transcripts[0].items[0].body else {
            panic!()
        };
        blocks
            .iter()
            .map(|b| match b {
                MdBlock::Code { fence, .. } => fence.clone(),
                _ => panic!("{b:?}"),
            })
            .collect()
    };
    let changes = s.take_changes();
    assert_eq!(fences(&changes), vec![None, None], "no catalog yet");

    mac.event(&mut s, Event::Catalog(diagrams()));
    let changes = s.take_changes();
    assert_eq!(changes.catalog.as_ref().unwrap()[0].show, "panel:hal.diagrams/fence");
    let mount = crate::FenceMount {
        show: "panel:hal.diagrams/fence".into(),
        props: json!({"lang": "mermaid", "source": "graph TD"}).to_string(),
    };
    assert_eq!(fences(&changes), vec![Some(mount), None], "the streaming block stays code");
    // The same catalog again changes nothing.
    mac.event(&mut s, Event::Catalog(diagrams()));
    let changes = s.take_changes();
    assert!(changes.catalog.is_none() && changes.transcripts.is_empty());
}

#[test]
fn a_copy_from_a_phone_action_reaches_the_app() {
    let mut s = session();
    let mut mac = connected(&mut s);
    mac.event(&mut s, Event::CopyText { text: "graph TD".into() });
    assert_eq!(s.take_changes().copy_text.as_deref(), Some("graph TD"));
    assert_eq!(s.take_changes().copy_text, None);
}

#[test]
fn the_welcome_brings_the_catalog() {
    let mut s = session();
    s.set_server(paths(), device());
    let conn = opened(&s.take_effects());
    let Response::Welcome(mut w) = welcome(None) else { panic!() };
    w.catalog = Some(diagrams());
    handshake(&mut s, conn, TOKEN, Response::Welcome(w));
    let changes = s.take_changes();
    assert_eq!(
        changes.catalog,
        Some(vec![crate::FenceClaim {
            language: "mermaid".into(),
            show: "panel:hal.diagrams/fence".into()
        }])
    );
}

#[test]
fn a_view_mounted_again_gets_its_scene_again() {
    let mut s = session();
    let mut mac = connected(&mut s);
    let plugin = "hal.diagrams".to_owned();
    let show = |s: &mut Session, mac: &mut Mac| -> u64 {
        let view = s.mount_view("panel:hal.diagrams/fence".into(), "{}".into(), 360.0, 0.0);
        mac.read(&s.take_effects());
        // As the Mac does: each mounted view gets the scenes it names.
        let scene = scene("accent");
        mac.event(s, Event::Scene { plugin: plugin.clone(), name: "d".into(), version: 1, scene });
        mac.event(s, Event::View { view, rev: 1, plugin: plugin.clone(), nodes: nodes() });
        view
    };
    let view = show(&mut s, &mut mac);
    assert_eq!(s.take_changes().scenes.len(), 1);
    // Off screen and back (switching threads), before or after a take.
    s.unmount_view(view);
    let changes = s.take_changes();
    assert!(changes.views.is_empty() && changes.scenes.is_empty());
    let again = show(&mut s, &mut mac);
    let changes = s.take_changes();
    assert_eq!(changes.scenes.len(), 1, "the scene again, for the new view");
    assert_eq!(changes.scenes[0].key, "hal.diagrams/d@1");
    s.unmount_view(again);
    show(&mut s, &mut mac);
    assert_eq!(s.take_changes().scenes.len(), 1, "unmounted and mounted again in one take");
}

#[test]
fn a_scene_set_after_the_tree_naming_it_is_shown_then_dropped() {
    let mut s = session();
    let mut mac = connected(&mut s);
    let plugin = "hal.diagrams".to_owned();
    let view = s.mount_view("panel:hal.diagrams/fence".into(), "{}".into(), 1.0, f32::NAN);
    let sent = mac.read(&s.take_effects());
    assert_eq!(sent[0].1["height"], 0.0, "a NaN from the layout goes as 0");
    mac.event(&mut s, Event::View { view, rev: 1, plugin: plugin.clone(), nodes: nodes() });
    mac.event(
        &mut s,
        Event::Scene {
            plugin: plugin.clone(),
            name: "d".into(),
            version: 1,
            scene: scene("accent"),
        },
    );
    assert_eq!(s.take_changes().scenes.len(), 1);
    // The next tree doesn't show it: the core lets it go.
    let mut root = ViewNode::new(NodeKind::Container);
    root.children = vec![];
    mac.event(&mut s, Event::View { view, rev: 2, plugin, nodes: vec![root] });
    s.take_changes();
    assert_eq!(s.mounted().held_scenes(), 0);
}
