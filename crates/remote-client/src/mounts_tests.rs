use std::collections::HashSet;

use hal_remote_proto::{self as proto, Request, view::NodeKind};

use super::{InputEvent, MAX_PHONE_LIST_ROWS, MountSpec, Mounts, Policy};

fn panel(show: &str) -> MountSpec {
    MountSpec { show: show.into(), width: 400., height: 300., ..MountSpec::default() }
}

fn child(parent: u64, slot: &str) -> MountSpec {
    MountSpec { slot: Some(proto::SlotOf { parent, id: slot.into() }), ..panel("panel:p/child") }
}

fn offering(shows: &[(&str, &str)]) -> proto::Catalog {
    proto::Catalog {
        panels: (shows.iter())
            .map(|(plugin, panel)| proto::PanelOffer {
                plugin: (*plugin).into(),
                panel: (*panel).into(),
                title: (*panel).into(),
                project: None,
                scope: proto::PanelScope::App,
                icon: None,
                extension_point: None,
                summary: None,
                order: None,
                threads: None,
            })
            .collect(),
        ..proto::Catalog::default()
    }
}

/// A tree with a lazy list `l` of `items` and a text input `q`.
fn tree(items: &[&str], input: &str) -> Vec<proto::ViewNode> {
    vec![
        proto::ViewNode::new(NodeKind::List {
            id: "l".into(),
            items: items.iter().map(|s| (*s).to_owned()).collect(),
            follow_tail: false,
            rows: true,
        }),
        proto::ViewNode::new(NodeKind::TextInput {
            id: "q".into(),
            placeholder: String::new(),
            max_lines: 1,
            value: Some(input.into()),
            edit: 0,
            reset: 0,
            intercept: vec![],
        }),
    ]
}

fn row(key: &str) -> proto::ListRow {
    proto::ListRow { key: key.into(), nodes: vec![proto::ViewNode::new(NodeKind::Terminal)] }
}

fn mounted_view(request: &Request) -> (u64, proto::FormFactor) {
    match request {
        Request::MountView { view, form_factor, .. } => (*view, *form_factor),
        other => panic!("not a mount: {other:?}"),
    }
}

#[test]
fn a_desktop_store_mounts_as_a_desktop_and_parents_before_children() {
    let mut m = Mounts::new(Policy::DESKTOP);
    let (parent, request) = m.mount(panel("panel:p/a"));
    assert_eq!(mounted_view(&request).1, proto::FormFactor::Desktop);
    let (kid, _) = m.mount(child(parent, "s"));
    // Handles go up in mount order, and a slot's parent is always older.
    let (mounts, _) = m.welcome(Some(offering(&[("p", "a")])));
    let order: Vec<u64> = mounts.iter().map(|r| mounted_view(r).0).collect();
    assert_eq!(order, vec![parent, kid]);
    assert!(mounts.iter().all(|r| mounted_view(r).1 == proto::FormFactor::Desktop));
}

#[test]
fn a_child_waits_for_a_parent_that_isnt_offered() {
    let mut m = Mounts::new(Policy::DESKTOP);
    let (parent, _) = m.mount(panel("panel:p/a"));
    let (_kid, _) = m.mount(child(parent, "s"));
    m.welcome(Some(offering(&[("p", "a")])));
    // The host doesn't offer the parent on this connection.
    assert!(m.view_gone(parent, "not now".into(), true));
    let (mounts, _) = m.welcome(Some(proto::Catalog::default()));
    assert!(mounts.is_empty(), "nothing mounts without its parent: {mounts:?}");
    // Offered again: the parent, then its child.
    m.set_catalog(offering(&[("p", "a")]));
    let again: Vec<u64> = m.remount_offered().into_iter().map(|(v, _)| v).collect();
    assert_eq!(again, vec![parent, parent + 1]);
}

#[test]
fn a_desktop_launcher_waits_until_the_catalog_lists_it() {
    let mut m = Mounts::new(Policy::DESKTOP);
    let (view, _) = m.mount(panel("foo:new"));
    assert!(m.view_gone(view, "not now".into(), true));
    let mut catalog = proto::Catalog {
        entries: vec![proto::EntryOffer {
            plugin: "foo".into(),
            reference: "foo:open".into(),
            title: "Foo".into(),
            icon: None,
            detail: None,
            keywords: Vec::new(),
            project: None,
        }],
        ..proto::Catalog::default()
    };
    assert!(m.set_catalog(catalog.clone()));
    assert!(m.remount_offered().is_empty());

    catalog.entries[0].reference = "foo:new".into();
    assert!(m.set_catalog(catalog));
    let again = m.remount_offered();
    assert!(
        matches!(
            again.as_slice(),
            [(id, Request::MountView { show, .. })] if *id == view && show == "foo:new"
        ),
        "{again:?}"
    );
}

#[test]
fn a_desktop_file_is_retried_on_the_next_catalog_change() {
    let mut m = Mounts::new(Policy::DESKTOP);
    let (view, _) = m.mount(panel("file:/x"));
    assert!(m.view_gone(view, "still starting".into(), true));
    assert!(m.set_catalog(offering(&[("p", "a")])));
    let again = m.remount_offered();
    assert!(
        matches!(
            again.as_slice(),
            [(id, Request::MountView { show, .. })] if *id == view && show == "file:/x"
        ),
        "{again:?}"
    );
}

#[test]
fn a_fresh_welcome_drops_a_desktops_rows_and_commands_but_keeps_its_text() {
    let mut m = Mounts::new(Policy::DESKTOP);
    let (view, _) = m.mount(panel("panel:p/a"));
    m.welcome(Some(offering(&[("p", "a")])));
    m.tree(view, 1, "p".into(), tree(&["k1", "k2"], ""));
    assert_eq!(m.list_rows(view, "l", 0, 2).len(), 1);
    assert!(m.rows(view, "l".into(), vec![row("k1"), row("k2")]));
    let command =
        proto::ViewCommand { name: "go".into(), title: "Go".into(), on: None, keys: Vec::new() };
    assert!(m.set_commands(view, vec![command]));
    m.input(view, "q".into(), "draft".into(), 5, InputEvent::Changed).expect("an input");
    m.take();

    let (mounts, _) = m.welcome(Some(offering(&[("p", "a")])));
    assert_eq!(mounts.len(), 1);
    assert!(m.commands(view).is_empty(), "commands come afresh");
    assert!(m.run_command(view, "go".into()).is_none());
    let (_, requests) = m.tree(view, 1, "p".into(), tree(&["k1", "k2"], ""));
    // The draft goes again to the same input; no rows are asked for again.
    assert!(
        matches!(&requests[..], [Request::ViewInput { input, text, .. }] if input == "q" && text == "draft"),
        "{requests:?}"
    );
    // So the rows on screen are asked for afresh.
    assert_eq!(m.list_rows(view, "l", 0, 2).len(), 1);
}

#[test]
fn a_phone_store_keeps_rows_across_a_reconnect_and_asks_again() {
    let mut m = Mounts::new(Policy::PHONE);
    let (view, _) = m.mount(panel("panel:p/a"));
    m.welcome(Some(offering(&[("p", "a")])));
    m.tree(view, 1, "p".into(), tree(&["k1"], ""));
    m.list_rows(view, "l", 0, 1);
    m.rows(view, "l".into(), vec![row("k1")]);
    let (mounts, _) = m.welcome(Some(offering(&[("p", "a")])));
    assert_eq!(mounted_view(&mounts[0]).1, proto::FormFactor::Phone);
    let (_, requests) = m.tree(view, 1, "p".into(), tree(&["k1"], ""));
    assert!(matches!(&requests[..], [Request::ListRows { keys, .. }] if keys == &["k1"]));
}

#[test]
fn calls_drawn_from_an_older_connection_are_stale() {
    let mut m = Mounts::new(Policy::DESKTOP);
    let (view, _) = m.mount(panel("panel:p/a"));
    m.welcome(Some(offering(&[("p", "a")])));
    m.tree(view, 1, "p".into(), tree(&[], ""));
    let drawn = m.take().trees[0].generation;
    assert!(m.current(view, drawn));
    m.welcome(Some(offering(&[("p", "a")])));
    assert!(!m.current(view, drawn), "the tree it was drawn from is the old connection's");
    m.tree(view, 1, "p".into(), tree(&[], ""));
    let now = m.take().trees[0].generation;
    assert!(now > drawn && m.current(view, now));
    assert!(!m.current(view + 1, now), "not mounted");
}

#[test]
fn forget_ends_every_view_and_the_catalog() {
    let mut m = Mounts::new(Policy::DESKTOP);
    let (a, _) = m.mount(panel("panel:p/a"));
    let (b, _) = m.mount(child(a, "s"));
    m.welcome(Some(offering(&[("p", "a")])));
    m.take();
    let before = m.generation();
    m.forget("Forgotten");
    let taken = m.take();
    let gone: HashSet<u64> = taken.gone.iter().map(|g| g.view).collect();
    assert_eq!(gone, HashSet::from([a, b]));
    assert!(taken.gone.iter().all(|g| g.reason == "Forgotten" && !g.waiting));
    assert_eq!(taken.catalog.as_deref(), Some(&proto::Catalog::default()));
    assert!(m.views().next().is_none());
    assert!(m.generation() > before);
    assert!(m.action(a, "x".into()).is_none());
}

#[test]
fn released_rows_are_asked_for_again() {
    let mut m = Mounts::new(Policy::DESKTOP);
    let (view, _) = m.mount(panel("panel:p/a"));
    m.welcome(None);
    m.tree(view, 1, "p".into(), tree(&["k1", "k2", "k3"], ""));
    m.list_rows(view, "l", 0, 3);
    m.rows(view, "l".into(), vec![row("k1"), row("k2"), row("k3")]);
    m.release_rows(view, "l", &HashSet::from(["k3"]), 5);
    assert!(m.list_rows(view, "l", 0, 3).is_empty(), "within the slack: all kept");
    m.release_rows(view, "l", &HashSet::from(["k3"]), 0);
    let asked = m.list_rows(view, "l", 0, 3);
    assert!(matches!(&asked[..], [Request::ListRows { keys, .. }] if keys == &["k1", "k2"]));
}

/// A view its host refused mounts again under its own handle when asked
/// (its pane opened it again); one mounted now, or a handle never issued,
/// doesn't, and handles issued later are unaffected.
#[test]
fn a_refused_view_mounts_again_under_its_own_handle() {
    let mut m = Mounts::new(Policy::default());
    let (a, _) = m.mount(panel("panel:p/a"));
    let (b, _) = m.mount(panel("panel:p/b"));
    assert!(m.remount_as(a, panel("panel:p/a")).is_none(), "mounted now");
    assert!(m.view_gone(a, "no project there".into(), false));
    let again = m.remount_as(a, panel("panel:p/a")).expect("asks again");
    assert!(matches!(again, Request::MountView { view, .. } if view == a), "{again:?}");
    assert!(m.remount_as(b + 5, panel("panel:p/x")).is_none(), "never issued");
    let (c, _) = m.mount(panel("panel:p/c"));
    assert_eq!(c, b + 1);
}

#[test]
fn an_intercepted_key_carries_the_text_as_an_edit() {
    let mut mounts = Mounts::new(Policy::DESKTOP);
    let (view, _) = mounts.mount(panel("panel:p/a"));
    mounts.welcome(Some(offering(&[("p", "a")])));
    mounts.tree(view, 1, "p".into(), tree(&[], ""));

    let press = |mounts: &mut Mounts, id: &str, text: &str| {
        mounts.input_key(
            view,
            id.into(),
            "enter".into(),
            text.into(),
            u32::try_from(text.len()).unwrap(),
        )
    };
    assert!(press(&mut mounts, "missing", "a").is_none());
    assert!(matches!(press(&mut mounts, "q", ""),
        Some(Request::ViewInputKey { seq: 0, reset: 0, cursor: 0, input, key, text, .. })
        if input == "q" && key == "enter" && text.is_empty()));
    assert!(matches!(press(&mut mounts, "q", "ab"),
        Some(Request::ViewInputKey { seq: 1, reset: 0, cursor: 2, text, .. }) if text == "ab"));
    assert!(matches!(press(&mut mounts, "q", "ab"), Some(Request::ViewInputKey { seq: 1, .. })));
}

#[test]
fn a_file_is_shown_only_by_a_live_mounts_latest_tree() {
    let mut m = Mounts::new(Policy::default());
    let (a, _) = m.mount(panel("panel:p/log"));
    let file = |file| vec![proto::ViewNode::new(NodeKind::FileText { file, line_numbers: true })];
    assert_eq!(m.shows_file(a, 3), Some(false), "mounted, before its first tree");
    m.tree(a, 1, "p".into(), file(3));
    assert_eq!((m.shows_file(a, 3), m.shows_file(a, 4)), (Some(true), Some(false)));
    m.tree(a, 2, "p".into(), file(4));
    assert_eq!(m.shows_file(a, 3), Some(false), "its latest tree only");
    // Waiting to be offered again, or gone: neither.
    assert!(m.view_gone(a, "not now".into(), true));
    assert_eq!(m.shows_file(a, 4), None);
    let (b, _) = m.mount(panel("panel:p/log"));
    m.tree(b, 1, "p".into(), file(3));
    assert!(m.view_gone(b, "closed".into(), false));
    assert_eq!(m.shows_file(b, 3), None);
    // Mounted again: its old tree doesn't count until a new one comes.
    assert!(m.remount_as(b, panel("panel:p/log")).is_some());
    assert_eq!(m.shows_file(b, 3), Some(false));
}

/// A tree showing `show` in slot `id`.
fn slot_tree(id: &str, show: &str) -> Vec<proto::ViewNode> {
    vec![proto::ViewNode::new(NodeKind::Slot {
        show: show.into(),
        id: id.into(),
        props: Some(String::new()),
    })]
}

/// A panel in a slot the host ended because its parent stopped showing it
/// (as not offered) mounts again when the parent's tree shows that slot
/// again, not before; one ended for good, or in another slot, doesn't.
#[test]
fn a_slot_its_parent_shows_again_mounts_again() {
    let mut m = Mounts::new(Policy::DESKTOP);
    let (parent, _) = m.mount(panel("panel:p/a"));
    let (kid, _) = m.mount(child(parent, "s"));
    let (other, _) = m.mount(child(parent, "t"));
    let (failed, _) = m.mount(child(parent, "s"));
    m.welcome(Some(offering(&[("p", "a")])));
    m.tree(parent, 1, "p".into(), slot_tree("s", "panel:p/child"));
    assert!(m.remount_shown(parent).is_empty(), "all mounted");
    // The parent shows another slot: the host prunes them.
    m.tree(parent, 2, "p".into(), slot_tree("u", "panel:p/child"));
    assert!(m.view_gone(kid, "not shown".into(), true));
    assert!(m.view_gone(other, "not shown".into(), true));
    assert!(m.view_gone(failed, "broke".into(), false));
    assert!(m.remount_shown(parent).is_empty(), "not shown yet");
    // Shown again: only the waiting panel in that slot mounts.
    m.tree(parent, 3, "p".into(), slot_tree("s", "panel:p/child"));
    let again: Vec<u64> = m
        .remount_shown(parent)
        .iter()
        .map(|(v, r)| {
            assert_eq!(mounted_view(r).0, *v);
            *v
        })
        .collect();
    assert_eq!(again, [kid]);
    assert!(m.remount_shown(parent).is_empty(), "once");
    // Its own tree comes as for any mount.
    assert!(m.tree(kid, 1, "p".into(), tree(&[], "")).0);
}

/// The ids `remount_shown` mounts again, each request its own view's.
fn shown_again(m: &mut Mounts, parent: u64) -> Vec<u64> {
    (m.remount_shown(parent).iter())
        .map(|(v, r)| {
            assert_eq!(mounted_view(r).0, *v);
            *v
        })
        .collect()
}

/// A panel refused as not offered while its slot is shown waits for a
/// catalog: the parent's next trees, still showing it, don't ask again.
#[test]
fn a_slot_refused_while_shown_isnt_asked_for_on_each_tree() {
    let mut m = Mounts::new(Policy::DESKTOP);
    let (parent, _) = m.mount(panel("panel:p/a"));
    let (kid, _) = m.mount(child(parent, "s"));
    m.welcome(Some(offering(&[("p", "a")])));
    m.tree(parent, 1, "p".into(), slot_tree("s", "panel:p/child"));
    assert!(m.view_gone(kid, "not offered".into(), true));
    m.tree(parent, 2, "p".into(), slot_tree("s", "panel:p/child"));
    assert!(shown_again(&mut m, parent).is_empty());
    m.tree(parent, 3, "p".into(), slot_tree("s", "panel:p/child"));
    assert!(shown_again(&mut m, parent).is_empty());
}

/// Mounted again, pruned again: it waits, and mounts again the next time
/// its slot shows.
#[test]
fn a_slot_pruned_twice_mounts_again_twice() {
    let mut m = Mounts::new(Policy::DESKTOP);
    let (parent, _) = m.mount(panel("panel:p/a"));
    let (kid, _) = m.mount(child(parent, "s"));
    m.welcome(Some(offering(&[("p", "a")])));
    for rev in [1, 3] {
        m.tree(parent, rev, "p".into(), slot_tree("u", "panel:p/child"));
        assert!(m.view_gone(kid, "not shown".into(), true));
        assert!(shown_again(&mut m, parent).is_empty(), "not shown");
        m.tree(parent, rev + 1, "p".into(), slot_tree("s", "panel:p/child"));
        assert_eq!(shown_again(&mut m, parent), [kid]);
    }
}

/// A catalog change retries a waiting panel in a slot only when its
/// parent's tree shows that slot: else the host would end it again.
#[test]
fn a_catalog_change_retries_only_slots_their_parent_shows() {
    let mut m = Mounts::new(Policy::DESKTOP);
    let (parent, _) = m.mount(panel("panel:p/a"));
    let (shown, _) = m.mount(child(parent, "s"));
    let (hidden, _) = m.mount(child(parent, "t"));
    m.welcome(Some(offering(&[("p", "a")])));
    m.tree(parent, 1, "p".into(), slot_tree("s", "panel:p/child"));
    assert!(m.view_gone(shown, "not offered".into(), true));
    assert!(m.view_gone(hidden, "not shown".into(), true));
    let again: Vec<u64> = m.remount_offered().into_iter().map(|(v, _)| v).collect();
    assert_eq!(again, [shown]);
}

#[test]
fn clean_take_short_circuits_and_all_mutations_still_emit() {
    let mut m = Mounts::new(Policy::PHONE);
    let keys: Vec<String> = (0..200).map(|i| format!("r{i}")).collect();
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let mut views = Vec::new();
    for i in 0..5 {
        let (v, _) = m.mount(panel(&format!("panel:p/v{i}")));
        m.tree(v, 1, "p".into(), tree(&key_refs, "hello"));
        let list_rows: Vec<proto::ListRow> = keys.iter().map(|k| row(k)).collect();
        m.rows(v, "l".into(), list_rows);
        views.push(v);
    }
    assert!(m.is_dirty());
    let first = m.take();
    assert_eq!(first.trees.len(), 5);
    assert_eq!(first.rows.len(), 5);
    assert!(!m.is_dirty());

    // Clean take() returns empty Taken without touching views or cached rows.
    let clean = m.take();
    assert!(clean.trees.is_empty());
    assert!(clean.rows.is_empty());
    assert!(clean.commands.is_empty());
    assert!(clean.gone.is_empty());
    assert!(clean.scenes.is_empty());
    assert!(clean.catalog.is_none());
    assert!(clean.released.is_empty());

    // set_commands marks dirty and emits.
    assert!(m.set_commands(
        views[0],
        vec![proto::ViewCommand {
            name: "refresh".into(),
            title: "Refresh".into(),
            keys: vec![],
            on: None,
        }],
    ));
    assert!(m.is_dirty());
    assert_eq!(m.take().commands.len(), 1);
    assert!(!m.is_dirty());

    // scene marks dirty and emits when named by a tree.
    let mut scene_tree = tree(&key_refs, "hello");
    scene_tree.push(proto::ViewNode::new(NodeKind::Vector("chart".into())));
    m.tree(views[0], 2, "p".into(), scene_tree);
    let _ = m.take();
    assert!(m.scene(
        "p".into(),
        "chart".into(),
        1,
        proto::VectorScene {
            width: 10.0,
            height: 10.0,
            fit: proto::view::VectorFit::Contain,
            shapes: vec![],
        },
    ));
    assert!(m.is_dirty());
    let taken_scene = m.take();
    assert_eq!(taken_scene.scenes.len(), 1);
    assert_eq!(taken_scene.trees.len(), 1);
    assert!(!m.is_dirty());

    // set_catalog and report_catalog mark dirty and emit.
    assert!(m.set_catalog(offering(&[("p", "v0")])));
    assert!(m.is_dirty());
    assert!(m.take().catalog.is_some());
    m.report_catalog();
    assert!(m.is_dirty());
    assert!(m.take().catalog.is_some());

    // release_rows marks dirty and emits released keys.
    let keep: HashSet<&str> = ["r0", "r1"].into_iter().collect();
    m.release_rows(views[1], "l", &keep, 0);
    assert!(m.is_dirty());
    assert_eq!(m.take().released.len(), 1);

    // redraw_all marks dirty and re-emits trees, rows, and scenes.
    m.redraw_all();
    assert!(m.is_dirty());
    let redrawn = m.take();
    assert_eq!(redrawn.trees.len(), 5);
    assert_eq!(redrawn.scenes.len(), 1);

    // view_gone marks dirty and emits gone.
    assert!(m.view_gone(views[2], "closed".into(), false));
    assert!(m.is_dirty());
    assert_eq!(m.take().gone.len(), 1);

    // unmount cleans up without leaving stale dirty state.
    assert!(m.unmount(views[3]).is_some());
    assert!(!m.is_dirty());
}

#[test]
fn phone_lazy_list_caps_retained_and_reconnected_rows() {
    let mut m = Mounts::new(Policy::PHONE);
    let (v, _) = m.mount(panel("panel:p/v"));
    let keys: Vec<String> = (0..300).map(|i| format!("r{i}")).collect();
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let list_nodes = tree(&key_refs, "");
    m.tree(v, 1, "p".into(), list_nodes.clone());
    m.take();

    // Feed 300 rows in batches of 50 as the user scrolls.
    let mut total_released = 0usize;
    for chunk in keys.chunks(50) {
        let rows: Vec<proto::ListRow> = chunk.iter().map(|k| row(k)).collect();
        assert!(m.rows(v, "l".into(), rows));
        let taken = m.take();
        for (_, _, evicted) in taken.released {
            total_released += evicted.len();
        }
    }
    assert_eq!(total_released, 300 - MAX_PHONE_LIST_ROWS);

    // Reconnect: remount + first tree re-requests only the newest 128 rows, not all 300.
    let (remounts, _) = m.welcome(None);
    assert_eq!(remounts.len(), 1);
    let (_, reqs) = m.tree(v, 1, "p".into(), list_nodes);
    let asked: Vec<String> = reqs
        .into_iter()
        .flat_map(|r| match r {
            Request::ListRows { keys, .. } => keys,
            _ => Vec::new(),
        })
        .collect();
    assert_eq!(asked.len(), MAX_PHONE_LIST_ROWS);
    let asked_set: HashSet<&str> = asked.iter().map(String::as_str).collect();
    assert!(!asked_set.contains("r0"), "oldest rows were evicted");
    assert!(asked_set.contains("r172"), "newest 128 rows start at r172");
    assert!(asked_set.contains("r299"), "newest row is retained");
}

/// The plugin setting an input's text (its reset moving) is told to the
/// caller once, with the tree it came in: that text replaces what the
/// input shows, even focused. An edit's echo isn't a reset.
#[test]
fn a_plugins_reset_is_handed_over_once() {
    let mut m = Mounts::new(Policy::DESKTOP);
    let (view, _) = m.mount(panel("panel:p/a"));
    m.welcome(Some(offering(&[("p", "a")])));
    let with_reset = |text: &str, reset: u64| {
        let mut nodes = tree(&[], text);
        if let NodeKind::TextInput { reset: r, .. } = &mut nodes[1].kind {
            *r = reset;
        }
        nodes
    };
    m.tree(view, 1, "p".into(), with_reset("", 0));
    assert!(m.take().trees[0].resets.is_empty());
    m.input(view, "q".into(), "draft".into(), 5, InputEvent::Focus);
    m.tree(view, 2, "p".into(), with_reset("Saved prompt", 1));
    let taken = m.take();
    assert_eq!(taken.trees[0].resets, ["q"]);
    assert_eq!(taken.trees[0].inputs["q"], "Saved prompt");
    m.tree(view, 3, "p".into(), with_reset("Saved prompt", 1));
    assert!(m.take().trees[0].resets.is_empty(), "once");
}
