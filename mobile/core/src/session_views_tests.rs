//! Plugin views through the session: mounting, trees and scenes, the theme,
//! actions, reconnects, the catalog and phone-bound effects.

use hal_remote_proto::ViewNode;
use hal_remote_proto::view::{Color, Handler, NodeKind, VectorFit, VectorScene, VectorShape};
use hal_remote_proto::view::{EventKind, VectorHotspot};
use hal_remote_proto::{Catalog, FenceClaim as WireClaim, PanelOffer, PanelScope as WireScope};

use super::*;
use crate::{MdBlock, UiColor, UiKind, UiShape};

fn diagrams() -> Catalog {
    Catalog {
        fences: vec![WireClaim {
            language: "mermaid".into(),
            plugin: "hal.diagrams".into(),
            panel: "fence".into(),
        }],
        panels: Vec::new(),
        links: Vec::new(),
        entries: Vec::new(),
        viewers: Vec::new(),
    }
}

fn offer(plugin: &str, panel: &str, title: &str, project: Option<&str>) -> PanelOffer {
    PanelOffer {
        plugin: plugin.into(),
        panel: panel.into(),
        title: title.into(),
        project: project.map(Into::into),
        scope: WireScope::Project,
        icon: None,
        extension_point: None,
        summary: None,
        order: None,
        threads: None,
    }
}

/// Tasks for every project, Checks for `/site` only.
fn panels() -> Catalog {
    Catalog {
        panels: vec![
            offer("me.tasks", "tasks", "Tasks", None),
            offer("site.checks", "checks", "Checks", Some("/site")),
        ],
        ..diagrams()
    }
}

/// [`panels`], with Usage for the whole app, Changes for any thread, and
/// one of a scope this core doesn't know, in catalog (title) order.
fn scoped() -> Catalog {
    let scope = |mut p: PanelOffer, scope| {
        p.scope = scope;
        p
    };
    let mut catalog = panels();
    catalog.panels = vec![
        scope(offer("me.changes", "changes", "Changes", None), WireScope::Thread),
        scope(offer("me.future", "x", "Future", None), WireScope::Unknown),
        offer("site.checks", "checks", "Checks", Some("/site")),
        offer("me.tasks", "tasks", "Tasks", None),
        scope(offer("me.usage", "usage", "Usage", None), WireScope::App),
    ];
    catalog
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
    let view = s.mount_view("panel:hal.diagrams/fence".into(), "{}".into(), 360.0, 0.0, None, None);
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
    let changes = s.take_phone_changes();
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
    let changes = s.take_phone_changes();
    assert!(changes.scenes.is_empty());
    assert_eq!(changes.views.len(), 1);

    // A new version of the scene: the scene and the tree naming its new key.
    mac.event(
        &mut s,
        Event::Scene { plugin: plugin.clone(), name: "d".into(), version: 2, scene: scene("text") },
    );
    let changes = s.take_phone_changes();
    assert_eq!(changes.scenes[0].key, "hal.diagrams/d@2");
    let [ViewUpdate::Tree { tree }] = &changes.views[..] else { panic!() };
    assert!(
        tree.nodes.iter().any(|n| n.kind == UiKind::Vector { scene: "hal.diagrams/d@2".into() })
    );

    // A new theme: everything again, in its colors.
    s.set_theme(Theme::new([("text".to_owned(), 0x2222_22ff)].into(), false));
    let changes = s.take_phone_changes();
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
    let changes = s.take_phone_changes();
    assert!(changes.views.is_empty() && changes.scenes.is_empty());
    assert!(s.mounted().take().finish().1.is_empty());
}

#[test]
fn views_mount_again_after_a_reconnect_and_go_when_refused() {
    let mut s = session();
    // Mounted while offline: it goes once connected.
    s.set_server(paths(), device());
    let conn = opened(&s.take_effects());
    let view = s.mount_view("panel:a/b".into(), String::new(), 100.0, 50.0, None, None);
    let other = s.mount_view("panel:old/x".into(), String::new(), 100.0, 50.0, None, None);
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    let mounts = mac.read(&effects);
    assert_eq!(mounts.len(), 2, "{mounts:?}");
    assert_eq!(mounts[0].1["view"], view);
    // An older Mac doesn't know the request: that view goes.
    mac.error(&mut s, mounts[1].0, "This Mac doesn't know that request");
    let changes = s.take_phone_changes();
    assert_eq!(
        changes.views,
        vec![ViewUpdate::Gone {
            view: other,
            reason: "This Mac doesn't know that request".into(),
            waiting: false
        }]
    );
    mac.event(&mut s, Event::View { view, rev: 1, plugin: "a".into(), nodes: nodes() });
    s.take_phone_changes();

    // Lost and back: mounted again, at its latest size.
    s.resize_view(view, 200.0, 0.0);
    mac.read(&s.take_effects());
    let conn = reconnect(&mut s, mac.conn);
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    let mounts = mac.read(&effects);
    assert_eq!(mounts.len(), 1);
    assert_eq!(mounts[0].1["width"], 200.0);
    assert!(s.take_phone_changes().views.is_empty(), "the old tree stays until the new one");

    // The Mac ends it.
    let reason = "The plugin stopped".to_owned();
    mac.event(&mut s, Event::ViewGone { view, reason: reason.clone(), not_offered: false });
    let changes = s.take_phone_changes();
    assert_eq!(changes.views, vec![ViewUpdate::Gone { view, reason, waiting: false }]);
    s.view_action(view, "copy".into());
    assert!(mac.read(&s.take_effects()).is_empty(), "no actions for a view that's gone");
}

#[test]
fn forgetting_the_mac_ends_every_view() {
    let mut s = session();
    let _mac = connected(&mut s);
    let view = s.mount_view("panel:a/b".into(), String::new(), 1.0, 0.0, None, None);
    s.take_phone_changes();
    s.forget();
    let changes = s.take_phone_changes();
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
    let changes = s.take_phone_changes();
    assert_eq!(fences(&changes), vec![None, None], "no catalog yet");

    mac.event(&mut s, Event::Catalog(diagrams()));
    let changes = s.take_phone_changes();
    assert_eq!(changes.catalog.as_ref().unwrap().fences[0].show, "panel:hal.diagrams/fence");
    let mount = crate::FenceMount {
        show: "panel:hal.diagrams/fence".into(),
        props: json!({"lang": "mermaid", "source": "graph TD"}).to_string(),
    };
    assert_eq!(fences(&changes), vec![Some(mount), None], "the streaming block stays code");
    // The same catalog again changes nothing.
    mac.event(&mut s, Event::Catalog(diagrams()));
    let changes = s.take_phone_changes();
    assert!(changes.catalog.is_none() && changes.transcripts.is_empty());
    // Another thread in a panel's list is news of the catalog alone: no
    // reply reads differently for it.
    for threads in [vec![], vec!["t".to_owned()], vec!["t".to_owned(), "t-2".to_owned()]] {
        let mut limited = panels();
        limited.panels[0].threads = Some(threads);
        mac.event(&mut s, Event::Catalog(limited));
        let changes = s.take_phone_changes();
        assert!(changes.catalog.is_some() && changes.transcripts.is_empty());
    }
    // The plugin that drew them gone: they're code again.
    mac.event(&mut s, Event::Catalog(Catalog { fences: Vec::new(), ..panels() }));
    assert_eq!(fences(&s.take_phone_changes()), vec![None, None]);
}

#[test]
fn a_copy_from_a_phone_action_reaches_the_app() {
    let mut s = session();
    let mut mac = connected(&mut s);
    mac.event(&mut s, Event::CopyText { text: "graph TD".into(), view: None });
    assert_eq!(s.take_phone_changes().copy_text.as_deref(), Some("graph TD"));
    assert_eq!(s.take_phone_changes().copy_text, None);
}

#[test]
fn the_welcome_brings_the_catalog() {
    let mut s = session();
    s.set_server(paths(), device());
    let conn = opened(&s.take_effects());
    let Response::Welcome(mut w) = welcome(None) else { panic!() };
    w.catalog = Some(diagrams());
    handshake(&mut s, conn, TOKEN, Response::Welcome(w));
    let changes = s.take_phone_changes();
    assert_eq!(
        changes.catalog,
        Some(crate::PhoneCatalog {
            fences: vec![crate::FenceClaim {
                language: "mermaid".into(),
                show: "panel:hal.diagrams/fence".into()
            }],
            panels: Vec::new(),
        })
    );
}

#[test]
fn panels_come_in_the_catalog_and_by_project() {
    let mut s = session();
    let mut mac = connected(&mut s);
    assert!(s.panels_for("/site").is_empty(), "nothing before a catalog");
    mac.event(&mut s, Event::Catalog(panels()));
    let catalog = s.take_phone_changes().catalog.expect("the catalog changed");
    let shows: Vec<&str> = catalog.panels.iter().map(|p| p.show.as_str()).collect();
    assert_eq!(shows, ["panel:me.tasks/tasks", "panel:site.checks/checks"]);
    assert_eq!(catalog.panels[1].project.as_deref(), Some("/site"));
    assert_eq!(catalog.panels[0].title, "Tasks");
    assert_eq!(catalog.panels[0].plugin, "me.tasks");
    let titles = |project: &str| -> Vec<String> {
        s.panels_for(project).into_iter().map(|p| p.title).collect()
    };
    assert_eq!(titles("/site"), ["Tasks", "Checks"]);
    assert_eq!(titles("/other"), ["Tasks"]);
    // The same again isn't a change.
    mac.event(&mut s, Event::Catalog(panels()));
    assert_eq!(s.take_phone_changes().catalog, None);
}

#[test]
fn a_panel_mounts_with_its_project_again_after_a_reconnect() {
    let mut s = session();
    let mut mac = connected(&mut s);
    let view = s.mount_view(
        "panel:me.tasks/tasks".into(),
        String::new(),
        360.0,
        0.0,
        Some("/site".into()),
        None,
    );
    let sent = mac.read(&s.take_effects());
    assert_eq!(sent[0].1["project"], "/site");
    assert_eq!(sent[0].1["view"], view);
    let fence = s.mount_view("panel:hal.diagrams/fence".into(), "{}".into(), 1.0, 0.0, None, None);
    let sent = mac.read(&s.take_effects());
    assert!(sent[0].1.get("project").is_none(), "a code block has none: {:?}", sent[0].1);
    let conn = reconnect(&mut s, mac.conn);
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    let mounts = mac.read(&effects);
    let project = |v: u64| mounts.iter().find(|m| m.1["view"] == v).map(|m| m.1["project"].clone());
    assert_eq!(project(view), Some(json!("/site")));
    assert_eq!(project(fence), Some(serde_json::Value::Null));
}

#[test]
fn a_view_mounted_again_gets_its_scene_again() {
    let mut s = session();
    let mut mac = connected(&mut s);
    let plugin = "hal.diagrams".to_owned();
    let show = |s: &mut Session, mac: &mut Mac| -> u64 {
        let view =
            s.mount_view("panel:hal.diagrams/fence".into(), "{}".into(), 360.0, 0.0, None, None);
        mac.read(&s.take_effects());
        // As the Mac does: each mounted view gets the scenes it names.
        let scene = scene("accent");
        mac.event(s, Event::Scene { plugin: plugin.clone(), name: "d".into(), version: 1, scene });
        mac.event(s, Event::View { view, rev: 1, plugin: plugin.clone(), nodes: nodes() });
        view
    };
    let view = show(&mut s, &mut mac);
    assert_eq!(s.take_phone_changes().scenes.len(), 1);
    // Off screen and back (switching threads), before or after a take.
    s.unmount_view(view);
    let changes = s.take_phone_changes();
    assert!(changes.views.is_empty() && changes.scenes.is_empty());
    let again = show(&mut s, &mut mac);
    let changes = s.take_phone_changes();
    assert_eq!(changes.scenes.len(), 1, "the scene again, for the new view");
    assert_eq!(changes.scenes[0].key, "hal.diagrams/d@1");
    s.unmount_view(again);
    show(&mut s, &mut mac);
    assert_eq!(s.take_phone_changes().scenes.len(), 1, "unmounted and mounted again in one take");
}

#[test]
fn a_scene_set_after_the_tree_naming_it_is_shown_then_dropped() {
    let mut s = session();
    let mut mac = connected(&mut s);
    let plugin = "hal.diagrams".to_owned();
    let view =
        s.mount_view("panel:hal.diagrams/fence".into(), "{}".into(), 1.0, f32::NAN, None, None);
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
    assert_eq!(s.take_phone_changes().scenes.len(), 1);
    // The next tree doesn't show it: the core lets it go.
    let mut root = ViewNode::new(NodeKind::Container);
    root.children = vec![];
    mac.event(&mut s, Event::View { view, rev: 2, plugin, nodes: vec![root] });
    s.take_phone_changes();
    assert_eq!(s.mounted().held_scenes(), 0);
}

#[test]
fn views_the_mac_didnt_offer_yet_mount_when_a_catalog_does() {
    // As after a restart in place: the phone is back before the plugins.
    let mut s = session();
    let mut mac = connected(&mut s);
    let fence = s.mount_view(
        "panel:hal.diagrams/fence".into(),
        "{\"lang\":\"mermaid\"}".into(),
        360.0,
        0.0,
        None,
        None,
    );
    let checks = s.mount_view(
        "panel:site.checks/checks".into(),
        String::new(),
        300.0,
        0.0,
        Some("/site".into()),
        None,
    );
    let elsewhere = s.mount_view(
        "panel:site.checks/checks".into(),
        String::new(),
        300.0,
        0.0,
        Some("/other".into()),
        None,
    );
    let crashed = s.mount_view(
        "panel:me.tasks/tasks".into(),
        String::new(),
        300.0,
        0.0,
        Some("/site".into()),
        None,
    );
    let mounts = mac.read(&s.take_effects());
    assert_eq!(mounts.len(), 4);
    for (id, _) in &mounts {
        mac.reply(&mut s, *id, Response::Done);
    }
    let not_offered =
        |view| Event::ViewGone { view, reason: "Not offered".into(), not_offered: true };
    for view in [fence, checks, elsewhere] {
        mac.event(&mut s, not_offered(view));
    }
    mac.event(
        &mut s,
        Event::ViewGone { view: crashed, reason: "Crashed".into(), not_offered: false },
    );
    let changes = s.take_phone_changes();
    let waiting: Vec<(u64, bool)> = (changes.views.iter())
        .map(|v| match v {
            ViewUpdate::Gone { view, waiting, .. } => (*view, *waiting),
            ViewUpdate::Tree { .. } => panic!("{v:?}"),
        })
        .collect();
    assert_eq!(waiting, [(fence, true), (checks, true), (elsewhere, true), (crashed, false)]);
    s.view_action(fence, "copy".into());
    s.resize_view(fence, 320.0, 0.0);
    assert!(mac.read(&s.take_effects()).is_empty(), "nothing for a waiting view");

    // The plugins have loaded: the views it offers mount again, as they were.
    mac.event(&mut s, Event::Catalog(panels()));
    let mounts = mac.read(&s.take_effects());
    let views: Vec<_> = mounts.iter().map(|m| m.1["view"].as_u64().unwrap()).collect();
    assert_eq!(views, [fence, checks], "not /other's, nor the crashed one");
    assert_eq!(mounts[0].1["props"], "{\"lang\":\"mermaid\"}");
    assert_eq!(mounts[0].1["width"], 320.0, "at its latest size");
    assert_eq!(mounts[1].1["project"], "/site");
    mac.event(
        &mut s,
        Event::View { view: fence, rev: 1, plugin: "hal.diagrams".into(), nodes: nodes() },
    );
    let changes = s.take_phone_changes();
    assert!(matches!(&changes.views[..], [ViewUpdate::Tree { tree }] if tree.view == fence));
    // Once mounted, the same catalog again mounts nothing more.
    mac.event(&mut s, Event::Catalog(Catalog::default()));
    mac.event(&mut s, Event::Catalog(panels()));
    assert!(mac.read(&s.take_effects()).is_empty());

    // A reconnect mounts only the waiting views the welcome's catalog offers.
    let conn = reconnect(&mut s, mac.conn);
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    let views: Vec<_> = mac.read(&effects).iter().map(|m| m.1["view"].as_u64().unwrap()).collect();
    assert_eq!(views, [fence, checks], "the waiting one for /other stays waiting");
    s.unmount_view(elsewhere);
    mac.event(&mut s, Event::Catalog(Catalog::default()));
    let mut both = panels();
    both.panels[1].project = None;
    mac.event(&mut s, Event::Catalog(both));
    let sent = mac.read(&s.take_effects());
    let mounted: Vec<_> = (sent.iter()).filter(|m| m.1["request"] == "mount_view").collect();
    assert!(mounted.iter().all(|m| m.1["view"] != elsewhere), "unmounted: {sent:?}");
}

#[test]
fn panels_are_placed_by_scope() {
    let mut s = session();
    let mut mac = connected(&mut s);
    assert!(s.app_panels().is_empty(), "nothing before a catalog");
    mac.event(&mut s, Event::Catalog(scoped()));
    let catalog = s.take_phone_changes().catalog.expect("the catalog changed");
    let scopes: Vec<(&str, crate::PanelScope)> =
        catalog.panels.iter().map(|p| (p.title.as_str(), p.scope)).collect();
    assert_eq!(
        scopes,
        [
            ("Changes", crate::PanelScope::Thread),
            ("Checks", crate::PanelScope::Project),
            ("Tasks", crate::PanelScope::Project),
            ("Usage", crate::PanelScope::App),
        ],
        "one of a scope it doesn't know isn't listed"
    );
    let titles = |panels: Vec<crate::PanelInfo>| -> Vec<String> {
        panels.into_iter().map(|p| p.title).collect()
    };
    assert_eq!(titles(s.app_panels()), ["Usage"]);
    assert_eq!(
        titles(s.panels_for("/site")),
        ["Checks", "Tasks", "Changes"],
        "the project's first"
    );
    assert_eq!(titles(s.panels_for("/other")), ["Tasks", "Changes"]);

    // A panel limited to some threads says so, and the list comes again
    // when another thread is added to it. An older host never says.
    let changes = |s: &Session| {
        let panels = s.panels_for("/site");
        panels.into_iter().find(|p| p.title == "Changes").expect("listed").threads
    };
    assert_eq!(changes(&s), None);
    for threads in [vec![], vec!["t-1".to_owned()], vec!["t-1".to_owned(), "t-2".to_owned()]] {
        let mut limited = scoped();
        let offer = limited.panels.iter_mut().find(|p| p.title == "Changes").unwrap();
        offer.threads = Some(threads.clone());
        mac.event(&mut s, Event::Catalog(limited));
        assert!(s.take_phone_changes().catalog.is_some(), "news");
        assert_eq!(changes(&s), Some(threads));
    }
}

#[test]
fn panels_of_every_scope_mount_again_as_they_were() {
    let mut s = session();
    let mut mac = connected(&mut s);
    mac.event(&mut s, Event::Catalog(scoped()));
    let mount = |s: &mut Session, show: &str, project: Option<&str>, thread: Option<&str>| {
        let (project, thread) = (project.map(Into::into), thread.map(Into::into));
        s.mount_view(show.into(), String::new(), 360.0, 0.0, project, thread)
    };
    let usage = mount(&mut s, "panel:me.usage/usage", None, None);
    let tasks = mount(&mut s, "panel:me.tasks/tasks", Some("/site"), None);
    let changes = mount(&mut s, "panel:me.changes/changes", Some("/site"), Some("t-1"));
    let sent = mac.read(&s.take_effects());
    let field = |sent: &[(u64, serde_json::Value)], view: u64, key: &str| {
        sent.iter().find(|m| m.1["view"] == view).map(|m| m.1[key].clone())
    };
    assert_eq!(field(&sent, usage, "project"), Some(serde_json::Value::Null));
    assert_eq!(field(&sent, usage, "thread"), Some(serde_json::Value::Null));
    assert_eq!(field(&sent, tasks, "project"), Some(json!("/site")));
    assert_eq!(field(&sent, changes, "thread"), Some(json!("t-1")));

    // A reconnect mounts each again with what it had.
    let conn = reconnect(&mut s, mac.conn);
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    let sent = mac.read(&effects);
    assert_eq!(field(&sent, usage, "thread"), Some(serde_json::Value::Null));
    assert_eq!(field(&sent, changes, "project"), Some(json!("/site")));
    assert_eq!(field(&sent, changes, "thread"), Some(json!("t-1")));
    for (id, _) in &sent {
        mac.reply(&mut s, *id, Response::Done);
    }

    // After a restart the plugins aren't loaded yet: all three wait, then
    // mount again when a catalog offers them, by their own scope's rule.
    for view in [usage, tasks, changes] {
        mac.event(&mut s, Event::ViewGone { view, reason: "Not yet".into(), not_offered: true });
    }
    s.take_phone_changes();
    mac.event(&mut s, Event::Catalog(Catalog::default()));
    assert!(mac.read(&s.take_effects()).is_empty());
    mac.event(&mut s, Event::Catalog(scoped()));
    let sent = mac.read(&s.take_effects());
    let views: Vec<_> = sent.iter().map(|m| m.1["view"].as_u64().unwrap()).collect();
    assert_eq!(views, [usage, tasks, changes]);
    assert_eq!(field(&sent, changes, "thread"), Some(json!("t-1")));

    // One whose scope changed under it isn't offered any more: it waits.
    for (id, _) in &sent {
        mac.reply(&mut s, *id, Response::Done);
    }
    mac.event(
        &mut s,
        Event::ViewGone { view: usage, reason: "Not offered".into(), not_offered: true },
    );
    let mut moved = scoped();
    moved.panels[4].scope = WireScope::Project;
    mac.event(&mut s, Event::Catalog(moved));
    assert!(mac.read(&s.take_effects()).is_empty(), "an app panel's mount takes no project");
}

/// A panel with input `q` holding `value` (as the Mac has it: its `edit`
/// and `reset`) and the list `issues` of `keys`.
fn panel(value: &str, edit: u64, reset: u64, keys: &[&str]) -> Vec<ViewNode> {
    let input = ViewNode::new(NodeKind::TextInput {
        id: "q".into(),
        placeholder: String::new(),
        max_lines: 1,
        value: Some(value.into()),
        edit,
        reset,
        intercept: vec![],
    });
    let list = ViewNode::new(NodeKind::List {
        id: "issues".into(),
        items: keys.iter().map(|k| (*k).to_owned()).collect(),
        follow_tail: false,
        rows: true,
    });
    let mut root = ViewNode::new(NodeKind::Container);
    root.children = vec![0, 1];
    vec![input, list, root]
}

/// The text the app is told to show in input `q`.
fn shown(changes: &Changes) -> String {
    let [ViewUpdate::Tree { tree }] = &changes.views[..] else { panic!("{:?}", changes.views) };
    tree.nodes
        .iter()
        .find_map(|n| match &n.kind {
            UiKind::TextInput { value, .. } => Some(value.clone()),
            _ => None,
        })
        .expect("an input")
}

/// A mounted panel on a connected session.
fn mounted_panel() -> (Session, Mac, u64) {
    let mut s = session();
    let mut mac = connected(&mut s);
    let view = s.mount_view("panel:me.tasks/tasks".into(), String::new(), 360.0, 0.0, None, None);
    mac.read(&s.take_effects());
    mac.event(
        &mut s,
        Event::View {
            view,
            rev: 1,
            plugin: "me.tasks".into(),
            nodes: panel("", 0, 0, &["a", "b", "c"]),
        },
    );
    s.take_phone_changes();
    (s, mac, view)
}

#[test]
fn inputs_keep_the_phones_text_until_the_mac_has_it() {
    let (mut s, mut mac, view) = mounted_panel();
    let tasks = || "me.tasks".to_owned();
    s.view_input(view, "q".into(), String::new(), 0, InputEvent::Focus);
    s.view_input(view, "q".into(), "bug".into(), 3, InputEvent::Changed);
    s.view_input(view, "nope".into(), "x".into(), 1, InputEvent::Changed);
    let sent = mac.read(&s.take_effects());
    assert_eq!(sent.len(), 2, "not for an input the tree hasn't got: {sent:?}");
    assert_eq!(sent[0].1["event"], "focus");
    assert_eq!(
        sent[1].1,
        json!({"request": "view_input", "view": view, "input": "q", "text": "bug", "cursor": 3,
               "seq": 1, "reset": 0, "event": "changed"})
    );
    // A tree from before the edit, while focused or not: the phone's text.
    mac.event(&mut s, Event::View { view, rev: 2, plugin: tasks(), nodes: panel("", 0, 0, &[]) });
    assert_eq!(shown(&s.take_phone_changes()), "bug");
    s.view_input(view, "q".into(), "bug".into(), 3, InputEvent::Blur);
    mac.read(&s.take_effects());
    mac.event(&mut s, Event::View { view, rev: 3, plugin: tasks(), nodes: panel("", 0, 0, &[]) });
    assert_eq!(shown(&s.take_phone_changes()), "bug", "its edit is on the way");
    // The Mac has it: its value from now on.
    mac.event(
        &mut s,
        Event::View { view, rev: 4, plugin: tasks(), nodes: panel("bug", 1, 0, &[]) },
    );
    assert_eq!(shown(&s.take_phone_changes()), "bug");
    mac.event(
        &mut s,
        Event::View { view, rev: 5, plugin: tasks(), nodes: panel("Bug", 1, 0, &[]) },
    );
    assert_eq!(shown(&s.take_phone_changes()), "Bug");
    // The plugin clears it after a submit, though the field is focused.
    s.view_input(view, "q".into(), String::new(), 0, InputEvent::Focus);
    s.view_input(view, "q".into(), "Bug 2".into(), 5, InputEvent::Submit);
    mac.read(&s.take_effects());
    mac.event(&mut s, Event::View { view, rev: 6, plugin: tasks(), nodes: panel("", 2, 1, &[]) });
    assert_eq!(shown(&s.take_phone_changes()), "");
}

#[test]
fn a_reconnect_sends_the_phones_text_again() {
    let (mut s, mut mac, view) = mounted_panel();
    s.view_input(view, "q".into(), "draft".into(), 5, InputEvent::Changed);
    mac.read(&s.take_effects());
    let conn = reconnect(&mut s, mac.conn);
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    assert_eq!(mac.read(&effects)[0].1["request"], "mount_view");
    // Mounted afresh: the Mac's input is empty, so the phone's goes again.
    mac.event(
        &mut s,
        Event::View { view, rev: 1, plugin: "me.tasks".into(), nodes: panel("", 0, 0, &["a"]) },
    );
    let sent = mac.read(&s.take_effects());
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].1["text"], "draft");
    assert_eq!(sent[0].1["seq"], 2);
    assert_eq!(shown(&s.take_phone_changes()), "draft");
}

#[test]
fn rows_are_asked_for_once_and_kept_by_key() {
    let (mut s, mut mac, view) = mounted_panel();
    s.list_rows(view, "issues", 1, 10);
    let sent = mac.read(&s.take_effects());
    assert_eq!(
        sent[0].1,
        json!({"request": "list_rows", "view": view, "list": "issues", "keys": ["b", "c"]})
    );
    // Asked already: nothing more.
    s.list_rows(view, "issues", 0, 3);
    let sent = mac.read(&s.take_effects());
    assert_eq!(sent[0].1["keys"], json!(["a"]));
    s.list_rows(view, "nope", 0, 3);
    assert!(mac.read(&s.take_effects()).is_empty());
    let row = |key: &str, text: &str| hal_remote_proto::ListRow {
        key: key.into(),
        nodes: vec![ViewNode::new(NodeKind::Text { content: text.into(), selectable: false })],
    };
    mac.event(
        &mut s,
        Event::ListRows { view, list: "issues".into(), rows: vec![row("b", "B"), row("zz", "Z")] },
    );
    let changes = s.take_phone_changes();
    let [rows] = &changes.rows[..] else { panic!("{:?}", changes.rows) };
    assert_eq!((rows.view, rows.list.as_str()), (view, "issues"));
    let keys: Vec<&str> = rows.rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys, ["b"], "not a key the list doesn't have");
    assert_eq!(
        rows.rows[0].nodes[rows.rows[0].root as usize].kind,
        UiKind::Text { content: "B".into(), selectable: false }
    );
    // Held: not asked again. A new theme hands it over again.
    s.list_rows(view, "issues", 1, 1);
    assert!(mac.read(&s.take_effects()).is_empty());
    s.set_theme(theme());
    assert_eq!(s.take_phone_changes().rows.len(), 1);
    // A list without it forgets it; back, it's asked for again.
    let nodes = panel("", 0, 0, &["a", "c"]);
    mac.event(&mut s, Event::View { view, rev: 2, plugin: "me.tasks".into(), nodes });
    let nodes = panel("", 0, 0, &["b"]);
    mac.event(&mut s, Event::View { view, rev: 3, plugin: "me.tasks".into(), nodes });
    s.take_phone_changes();
    s.list_rows(view, "issues", 0, 1);
    assert_eq!(mac.read(&s.take_effects())[0].1["keys"], json!(["b"]));
}

#[test]
fn commands_refusals_threads_and_terminals_reach_the_app() {
    let (mut s, mut mac, view) = mounted_panel();
    let new = hal_remote_proto::ViewCommand {
        name: "new".into(),
        title: "New issue".into(),
        on: None,
        keys: vec![],
    };
    mac.event(&mut s, Event::ViewCommands { view, commands: vec![new] });
    let changes = s.take_phone_changes();
    assert_eq!(changes.commands.len(), 1);
    assert_eq!(changes.commands[0].commands[0].title, "New issue");
    s.run_view_command(view, "delete".into());
    assert!(mac.read(&s.take_effects()).is_empty(), "not one it offers");
    s.run_view_command(view, "new".into());
    assert_eq!(
        mac.read(&s.take_effects())[0].1,
        json!({"request": "view_command", "view": view, "command": "new"})
    );
    mac.event(
        &mut s,
        Event::CapabilityRefused {
            view: Some(view),
            plugin: "me.tasks".into(),
            capability: "threads".into(),
            reason: "Allow it on the Mac first.".into(),
        },
    );
    mac.event(&mut s, Event::OpenThread { thread: "t-9".into(), view: None });
    mac.event(&mut s, Event::TerminalOutput { view, process: "sh".into() });
    mac.event(&mut s, Event::TerminalOutput { view, process: "sh".into() });
    let changes = s.take_phone_changes();
    assert_eq!(changes.refused.len(), 1);
    assert_eq!(changes.refused[0].capability, "threads");
    assert_eq!(changes.open_thread.as_deref(), Some("t-9"));
    assert_eq!(changes.terminals, vec![TerminalChanged { view, process: "sh".into() }]);
    let again = s.take_phone_changes();
    assert!(again.refused.is_empty() && again.open_thread.is_none() && again.terminals.is_empty());
}

#[test]
fn web_pages_a_tap_opens_go_to_their_panel_or_the_browser() {
    use hal_remote_proto::{LinkOffer, LinkOrigin};
    let (mut s, mut mac, _view) = mounted_panel();
    let pr = "https://github.com/*/*/pull/*";
    let mut catalog = scoped();
    catalog.links = vec![
        LinkOffer {
            pattern: pr.into(),
            plugin: "me.tasks".into(),
            panel: Some("tasks".into()),
            origin: LinkOrigin::Builtin,
        },
        LinkOffer {
            pattern: "https://github.com/*/*/commit/*".into(),
            plugin: "me.changes".into(),
            panel: Some("changes".into()),
            origin: LinkOrigin::Builtin,
        },
    ];
    mac.event(&mut s, Event::Catalog(catalog));
    let url = "https://github.com/o/r/pull/7";
    let link = s.link_panel(url).expect("a project panel claims it");
    assert_eq!(link.panel.show, "panel:me.tasks/tasks");
    assert_eq!(link.panel.scope, crate::PanelScope::Project);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&link.props).unwrap(),
        json!({"link": url})
    );
    assert!(s.link_panel("https://github.com/o/r/commit/a").is_none(), "a thread panel isn't one");
    assert!(s.link_panel("https://example.com/").is_none());
    mac.event(&mut s, Event::OpenUrl { url: url.into(), browser: false, view: None });
    let opened = s.take_phone_changes().open_url.expect("opened");
    assert_eq!(opened.url, url);
    assert_eq!(opened.panel, Some(link));
    // The plugin asked for the browser: past the claim.
    mac.event(&mut s, Event::OpenUrl { url: url.into(), browser: true, view: None });
    let opened = s.take_phone_changes().open_url.expect("opened");
    assert_eq!((opened.url.as_str(), opened.panel), (url, None));
    assert!(s.take_phone_changes().open_url.is_none());
}

#[test]
fn a_panel_in_a_slot_mounts_with_its_parent_and_goes_with_it() {
    let mut s = session();
    let mut mac = connected(&mut s);
    let tasks = s.mount_view(
        "panel:me.tasks/tasks".into(),
        String::new(),
        360.0,
        0.0,
        Some("/site".into()),
        None,
    );
    let card =
        s.mount_slot(tasks, "usage".into(), "panel:hal.usage/card".into(), "{}".into(), 320.0, 0.0);
    let inner = s.mount_slot(card, "x".into(), "panel:a/b".into(), String::new(), 300.0, 80.0);
    let sent = mac.read(&s.take_effects());
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[1].1["slot"], json!({"parent": tasks, "id": "usage"}));
    assert_eq!(sent[1].1["props"], "{}");
    assert!(sent[1].1.get("project").is_none(), "the Mac gives it its parent's: {:?}", sent[1].1);
    assert_eq!(sent[2].1["height"], 80.0);
    for (id, _) in &sent {
        mac.reply(&mut s, *id, Response::Done);
    }

    // After a reconnect, each mounts again after the one it's in.
    let conn = reconnect(&mut s, mac.conn);
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    let views: Vec<_> = mac.read(&effects).iter().map(|m| m.1["view"].as_u64().unwrap()).collect();
    assert_eq!(views, [tasks, card, inner]);

    // Its parent waits for the catalog (the Mac ends its slots' views with
    // it, alike): they mount again with it, in order.
    for view in [tasks, card, inner] {
        mac.event(
            &mut s,
            Event::ViewGone { view, reason: "Not offered".into(), not_offered: true },
        );
    }
    mac.event(&mut s, Event::Catalog(panels()));
    let views: Vec<_> =
        mac.read(&s.take_effects()).iter().map(|m| m.1["view"].as_u64().unwrap()).collect();
    assert_eq!(views, [tasks, card, inner], "the card isn't in the catalog, but its parent is");

    // A reconnect while its parent waits leaves it waiting too.
    mac.event(
        &mut s,
        Event::ViewGone { view: tasks, reason: "Not offered".into(), not_offered: true },
    );
    let conn = reconnect(&mut s, mac.conn);
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    assert!(mac.read(&effects).is_empty(), "no catalog offers Tasks");
    mac.event(&mut s, Event::Catalog(panels()));
    let views: Vec<_> =
        mac.read(&s.take_effects()).iter().map(|m| m.1["view"].as_u64().unwrap()).collect();
    assert_eq!(views, [tasks, card, inner]);

    // Unmounting the parent unmounts what's in its slots: one request, the
    // Mac drops them with it.
    s.unmount_view(tasks);
    let sent = mac.read(&s.take_effects());
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].1["request"], "unmount_view");
    s.unmount_view(card);
    s.resize_view(inner, 10.0, 0.0);
    assert!(mac.read(&s.take_effects()).is_empty(), "gone with it");
}
