use std::collections::{BTreeMap, HashMap};

use hal_sdk::unsaved::Draft;

use super::*;
use crate::workspaces::Workspaces;

#[test]
fn discovery_includes_minimised_panes_but_filters_their_tabs() {
    let mut w = Workspaces::default();
    w.list[0].tiling = Tiling::of_panes(&[
        &[&["file:/private"], &["remote:a:file:/demo"]],
        &[&["remote:b:file:/other"]],
    ]);
    let tiling = &mut w.list[0].tiling;
    assert!(tiling.minimise_pane(tiling.panes()[0].id));
    let views = w.for_agent("a");
    assert!(views.contains("(minimised)  file:/demo"), "{views}");
    assert!(!views.contains("private") && !views.contains("other"));
}

fn three_panes() -> Tiling {
    let mut t = Tiling::default();
    t.root.pane_mut(3).unwrap().show = "thread:a".into();
    t.root.insert(3, Pane::new(10, "thread:b"), Axis::Horizontal, false, &mut t.next_id);
    t.next_id = 11;
    t.focus(10);
    t
}

fn empty_ctx<'a>(
    t: &Tiling,
    catalog: &'a CatalogIndex<'a>,
    activity: &'a HashMap<String, host::ThreadState>,
) -> Ctx<'a> {
    Ctx {
        catalog,
        recent: OnceCell::new(),
        active: OnceCell::new(),
        threads: OnceCell::new(),
        shared_activity: Some(activity),
        activity: OnceCell::new(),
        projects: OnceCell::new(),
        now: OnceCell::new(),
        computers: OnceCell::new(),
        computer_titles: OnceCell::new(),
        own: None,
        incoming_reference: None,
        open: t.open_references(),
        panes: t.pane_count(),
        focused: t.focused(),
        ghost: None,
        widths: Vec::new(),
        glow: None,
        bare: false,
        numbered: Vec::new(),
        workspace: 0,
        dragging: None,
    }
}

fn has_click(nodes: &[hal_sdk::Node], action: &str) -> bool {
    nodes.iter().any(|n| n.on.iter().any(|h| h.event == EventKind::Click && h.action == action))
}

fn has_text(nodes: &[hal_sdk::Node], needle: &str) -> bool {
    nodes.iter().any(|n| matches!(&n.kind, NodeKind::Text(t) if t.content == needle))
}

fn has_id(nodes: &[hal_sdk::Node], id: &str) -> bool {
    nodes.iter().any(|n| n.id.as_deref() == Some(id))
}

#[test]
fn sidebar_and_last_content_pane_cannot_be_minimised() {
    let mut t = Tiling::default();
    assert!(!t.can_minimise(2), "sidebar cannot be minimised");
    assert!(!t.can_minimise(3), "sole content pane beside sidebar cannot be minimised");
    assert!(!t.minimise_pane(2));
    assert!(!t.minimise_pane(3));
    assert!(!t.minimise_pane(999));

    // Without the sidebar, a lone pane still cannot be minimised.
    t.close(2);
    assert_eq!(ids(&t), [3]);
    assert!(!t.can_minimise(3));
    assert!(!t.minimise_pane(3));
    assert!(t.minimised_panes().is_empty());
}

#[test]
fn minimise_and_restore_preserves_tabs_names_history_and_exact_sizes() {
    let mut t = three_panes();
    // Resize the horizontal split to custom shares.
    assert!(t.root.set_sizes(1, &[0.2, 0.3, 0.5]));
    {
        let p = t.root.pane_mut(10).unwrap();
        p.navigate("thread:b2");
        p.add_tab("terminal:term-1");
        p.add_tab("file:/work/readme.md");
        p.rename_tab(0, "My thread");
        p.switch_tab(0);
    }
    let before_sizes = sizes(&t);
    let before_ids = ids(&t);

    assert!(t.minimise_pane(10));
    assert_eq!(ids(&t), [2, 3]);
    assert_eq!(t.focused(), 3);
    assert_eq!(t.minimised_panes().len(), 1);
    assert!(t.has_pane(10));

    // Restoring while the remaining tree hasn't changed puts back exact sizes.
    assert_eq!(t.restore_minimised_pane(10, None), Some(10));
    assert_eq!(ids(&t), before_ids);
    assert_eq!(sizes(&t), before_sizes);
    assert_eq!(t.focused(), 10);
    assert!(t.minimised_panes().is_empty());
    let p = t.root.pane(10).unwrap();
    assert_eq!(p.tab_shows(), ["thread:b2", "terminal:term-1", "file:/work/readme.md"]);
    assert_eq!(p.tab_names(), [Some("My thread"), None, None]);
    assert_eq!(p.back, ["thread:b"]);
}

#[test]
fn restore_falls_back_to_neighbour_anchor_then_command_pane() {
    let mut t = three_panes();
    t.root.insert(10, Pane::new(11, "thread:c"), Axis::Vertical, false, &mut t.next_id);
    t.next_id = 12;

    // Minimise pane 11 (below pane 10).
    assert!(t.minimise_pane(11));
    // Change the remaining tree so the exact `after` arrangement no longer matches.
    t.root.insert(3, Pane::new(12, "thread:d"), Axis::Horizontal, false, &mut t.next_id);
    t.next_id = 13;

    // Anchor still finds neighbour 10 and puts 11 vertically below 10.
    assert_eq!(t.restore_minimised_pane(11, None), Some(11));
    let rects = t.root.rects();
    let r10 = rects.iter().find(|(id, _)| *id == 10).unwrap().1;
    let r11 = rects.iter().find(|(id, _)| *id == 11).unwrap().1;
    assert!(near(r10[0], r11[0]) && near(r10[2], r11[2]), "stacked in same column");
    assert!(r10[3] <= r11[1] + 1e-4, "pane 11 restored below pane 10");

    // Now minimise 11 again and close its neighbour 10 so anchor is gone too.
    assert!(t.minimise_pane(11));
    t.close(10);
    assert!(!t.has_pane(10));

    // Restoring falls back beside the command pane without losing the pane.
    assert_eq!(t.restore_minimised_pane(11, None), Some(11));
    assert!(t.root.pane(11).is_some());
    assert_eq!(t.focused(), 11);
}

#[test]
fn minimised_pane_references_stay_offscreen_kept_and_discoverable() {
    let mut t = three_panes();
    {
        let p = t.root.pane_mut(10).unwrap();
        p.navigate("thread:b-now");
        p.add_tab("terminal:bg-1");
        p.switch_tab(0);
    }
    assert!(t.minimise_pane(10));

    let refs = t.references();
    assert!(refs.contains(&"thread:b-now".to_owned()));
    assert!(refs.contains(&"terminal:bg-1".to_owned()));

    let hidden = t.hidden_references();
    assert!(hidden.contains(&"thread:b-now".to_owned()));
    assert!(hidden.contains(&"terminal:bg-1".to_owned()));

    assert!(t.kept_references().contains(&"thread:b".to_owned()));
    assert!(t.open_references().contains(&"thread:b-now".to_owned()));
    assert!(t.shows("thread:b-now"));
    assert!(t.shows("terminal:bg-1"));
    assert_eq!(t.pane_of_tab("terminal:bg-1"), Some(10));

    let mut visited = Vec::new();
    assert!(t.visit_references(&mut |r| {
        visited.push(r.to_owned());
        true
    }));
    assert!(visited.contains(&"thread:b".to_owned()));
    assert!(visited.contains(&"terminal:bg-1".to_owned()));
}

#[test]
fn opening_a_reference_in_a_minimised_pane_restores_and_selects_its_tab() {
    let mut t = three_panes();
    t.root.pane_mut(10).unwrap().add_tab("thread:hidden-in-min");
    t.root.pane_mut(10).unwrap().switch_tab(0);
    assert!(t.minimise_pane(10));
    assert!(t.root.pane(10).is_none());

    // Opening a hidden tab inside the minimised pane restores the pane and activates that tab.
    assert!(t.place("thread:hidden-in-min", Placement::Auto));
    assert!(t.minimised_panes().is_empty());
    let p = t.root.pane(10).expect("pane restored");
    assert_eq!(p.show, "thread:hidden-in-min");
    assert_eq!(t.focused(), 10);

    // Fixed panel inside a minimised pane also restores instead of opening a duplicate.
    t.root.pane_mut(10).unwrap().navigate(FILES);
    assert!(t.minimise_pane(10));
    assert!(t.place(FILES, Placement::Auto));
    assert!(t.minimised_panes().is_empty());
    assert_eq!(t.root.pane(10).unwrap().show, FILES);
}

#[test]
fn cross_workspace_thread_open_and_ancestor_tab_restore_minimised_pane() {
    let mut ws = Workspaces::from_tiling(three_panes());
    ws.list[0].tiling.minimise_pane(10);
    ws.push_for_test(Tiling::for_workspace(0, None));
    ws.active = 1;

    // Clicking a thread that lives in a minimised pane of workspace 0 switches
    // to workspace 0 and restores that pane.
    let landing = ws
        .place_thread(
            "b",
            "thread:b",
            crate::OpenOrigin::General,
            crate::settings::OpenThreadPlacement::NewTab,
            |_| None,
            |_| None,
        )
        .expect("landed");
    assert_eq!(ws.active, 0);
    assert_eq!(landing.pane, 10);
    assert!(ws.list[0].tiling.minimised_panes().is_empty());
    assert_eq!(ws.list[0].tiling.root.pane(10).unwrap().show, "thread:b");

    // Minimise again and open a child thread whose parent is in the minimised pane.
    ws.list[0].tiling.minimise_pane(10);
    let child_landing = ws
        .place_thread(
            "b-child",
            "thread:b-child",
            crate::OpenOrigin::General,
            crate::settings::OpenThreadPlacement::NewPane,
            |id| (id == "b-child").then(|| ThreadParent::Thread("b".into())),
            |_| None,
        )
        .expect("child landed");
    assert_eq!(child_landing.pane, 10);
    assert!(ws.list[0].tiling.minimised_panes().is_empty());
    assert_eq!(
        ws.list[0].tiling.root.pane(10).unwrap().tab_shows(),
        ["thread:b", "thread:b-child"]
    );
}

#[test]
fn close_minimised_supports_undo_and_guards_unsaved_drafts() {
    let mut t = three_panes();
    t.root.pane_mut(10).unwrap().add_tab("terminal:term-z");
    assert!(t.minimise_pane(10));

    // Close cleanly and reopen via ⌘Z.
    assert!(t.close_minimised_pane(10));
    assert!(t.minimised_panes().is_empty());
    assert!(!t.has_pane(10));
    assert_eq!(t.reopen(), Some(10));
    assert!(t.root.pane(10).is_some());
    assert_eq!(t.root.pane(10).unwrap().tab_shows(), ["thread:b", "terminal:term-z"]);

    // Unsaved draft guard: closing a minimised pane with the sole open copy of
    // an unsaved file restores it and opens the unsaved confirmation card.
    const FILE: &str = "/tmp/unsaved-minimised.txt";
    t.root.pane_mut(10).unwrap().add_tab(&format!("file:{FILE}"));
    t.root.pane_mut(10).unwrap().switch_tab(0);
    assert!(t.minimise_pane(10));
    let mut drafts = BTreeMap::new();
    drafts.insert(FILE.to_owned(), Draft { saving: false, tries: 0, error: None, changed: None });
    crate::tiling::unsaved::set(drafts);

    assert!(t.close_minimised_with(10, |_| false));
    assert!(t.minimised_panes().is_empty(), "restored onto screen instead of silently discarded");
    assert!(t.root.pane(10).is_some());
    assert_eq!(t.root.pane(10).unwrap().show, format!("file:{FILE}"));
    assert!(t.unsaved.as_ref().is_some_and(|u| u.pane == 10 && u.path == FILE));

    // When another visible pane also shows the unsaved file, closing the
    // minimised pane does not need to prompt.
    t.root.pane_mut(3).unwrap().add_tab(&format!("file:{FILE}"));
    t.unsaved = None;
    assert!(t.minimise_pane(10));
    assert!(t.close_minimised_with(10, |_| false));
    assert!(t.minimised_panes().is_empty());
    assert!(t.root.pane(10).is_none());
    assert!(t.unsaved.is_none());

    crate::tiling::unsaved::set(BTreeMap::new());
}

#[test]
fn close_minimised_restores_and_asks_confirm_for_busy_tab() {
    let mut t = three_panes();
    t.root.pane_mut(10).unwrap().add_tab("terminal:running-server");
    t.root.pane_mut(10).unwrap().switch_tab(0);
    assert!(t.minimise_pane(10));

    // Closing a minimised pane with a busy tab restores it onto screen,
    // selects the busy tab, and sets confirm_close instead of killing it.
    assert!(t.close_minimised_with(10, |show| show == "terminal:running-server"));
    assert!(t.minimised_panes().is_empty());
    let p = t.root.pane(10).expect("restored onto screen");
    assert_eq!(p.show, "terminal:running-server");
    assert_eq!(t.confirm_close, Some(10));
}

#[test]
fn quiet_put_keeps_minimised_pane_minimised_and_preserves_focus() {
    let mut t = three_panes();
    assert!(t.minimise_pane(10));
    assert_eq!(t.focused(), 3);

    // Quiet `put(..., How::Tab, Some(10))` adds the tab inside the minimised
    // pane without un-minimising it or stealing focus.
    assert_eq!(t.put("thread:child", How::Tab, Some(10)), Ok(10));
    assert_eq!(t.focused(), 3);
    assert_eq!(t.minimised_panes().len(), 1);
    assert_eq!(t.minimised_panes()[0].pane.tab_shows(), ["thread:b", "thread:child"]);

    // Quiet `put(..., How::Auto, None)` for a reference already inside a
    // minimised pane leaves it minimised and preserves focus.
    assert_eq!(t.put("thread:b", How::Auto, None), Ok(10));
    assert_eq!(t.focused(), 3);
    assert_eq!(t.minimised_panes().len(), 1);
    assert_eq!(t.minimised_panes()[0].pane.show, "thread:b");

    // Quiet `put(..., How::Beside, Some(10))` opens beside a visible pane
    // without popping pane 10 back onto screen or changing focus.
    let beside_id = t.put("file:/tmp/out.txt", How::Beside, Some(10)).expect("opened beside");
    assert_ne!(beside_id, 10);
    assert_eq!(t.focused(), 3);
    assert_eq!(t.minimised_panes().len(), 1);
    assert_eq!(t.root.pane(beside_id).unwrap().show, "file:/tmp/out.txt");
}

#[test]
fn resizing_remaining_panes_while_minimised_is_not_reverted_on_restore() {
    let mut t = three_panes();
    t.root.insert(10, Pane::new(11, "thread:c"), Axis::Horizontal, false, &mut t.next_id);
    t.next_id = 12;
    assert!(t.minimise_pane(11));

    // User drags the divider between sidebar (2), pane 3, and pane 10.
    assert!(t.root.set_sizes(1, &[0.2, 0.25, 0.55]));
    assert_eq!(t.restore_minimised_pane(11, None), Some(11));
    // Exact snapshot wasn't replayed blindly, so pane 3 keeps its 0.25 share
    // while pane 10 halved to make room for pane 11 beside it.
    let rects = t.root.rects();
    let w3 = {
        let r = rects.iter().find(|(id, _)| *id == 3).unwrap().1;
        r[2] - r[0]
    };
    assert!(near(w3, 0.25), "user resize of pane 3 kept (got {w3})");
}

#[test]
fn close_reference_repair_and_replace_in_pane_handle_minimised_panes() {
    let mut t = three_panes();
    {
        let p = t.root.pane_mut(10).unwrap();
        p.add_tab("terminal:new");
        p.add_tab("thread:gone");
        p.switch_tab(0);
    }
    assert!(t.minimise_pane(10));

    // Async replacement (like `terminal-created`) updates a tab inside a
    // minimised pane without restoring it or stealing focus.
    assert_eq!(t.replace_in_pane_tree(10, "terminal:new", "terminal:t-live"), Some(false));
    assert_eq!(t.minimised_panes().len(), 1);
    assert!(t.shows("terminal:t-live"));
    assert!(!t.shows("terminal:new"));

    // Repair drops gone threads inside minimised panes.
    let mut dropped = Vec::new();
    let summary = |id: &str, updated_at: u64| ThreadSummary {
        id: id.into(),
        title: None,
        cwd: "/p".into(),
        status: ThreadStatus::Idle,
        updated_at,
        needs_input: false,
        pending_question: false,
        plugin_source: None,
        parent: None,
        background: false,
    };
    let threads = vec![summary("a", 1), summary("b", 2)];
    assert!(t.repair_threads_lazy(
        |id| matches!(id, "a" | "b"),
        || threads,
        Some("a".into()),
        |_| host::Existence::Present,
        &mut dropped,
    ));
    assert_eq!(t.minimised_panes()[0].pane.tab_shows(), ["thread:b", "terminal:t-live"]);
    assert!(dropped.contains(&"thread:gone".to_owned()));

    // Closing the remaining tabs one by one drops the tab first, then the pane.
    assert!(t.close_reference("terminal:t-live"));
    assert_eq!(t.minimised_panes()[0].pane.tab_shows(), ["thread:b"]);
    assert!(t.close_thread("b"));
    assert!(t.minimised_panes().is_empty());
}

#[test]
fn minimised_panes_round_trip_through_json_and_ignore_corrupt_entries() {
    let mut t = three_panes();
    t.root.pane_mut(10).unwrap().add_tab("terminal:term-1");
    t.root.pane_mut(10).unwrap().rename_tab(1, "Server");
    t.root.pane_mut(10).unwrap().switch_tab(0);
    assert!(t.minimise_pane(10));

    let json = t.to_json();
    let mut reloaded = Tiling::from_json(&json).expect("loads saved tiling");
    assert_eq!(reloaded.minimised_panes().len(), 1);
    assert!(reloaded.next_id > 10, "next_id stays above minimised pane id");
    assert_eq!(reloaded.minimised_panes()[0].pane.id, 10);
    assert_eq!(reloaded.minimised_panes()[0].pane.tab_shows(), ["thread:b", "terminal:term-1"]);
    assert_eq!(reloaded.minimised_panes()[0].pane.tab_names(), [None, Some("Server")]);
    assert!(reloaded.minimised_panes()[0].anchor.is_some());

    // Restoring after reload uses the persisted anchor.
    assert_eq!(reloaded.restore_minimised_pane(10, None), Some(10));
    assert_eq!(ids(&reloaded), [2, 3, 10]);

    // Corrupt, sidebar, and duplicate minimised entries are skipped cleanly.
    let Value::Object(mut map) = json else {
        unreachable!();
    };
    let Some(Value::Array(mut bad_entries)) = map.get("minimised").cloned() else {
        unreachable!();
    };
    // Duplicate of id 10, duplicate of visible id 3, sidebar entry, and garbage.
    bad_entries.push(bad_entries[0].clone());
    bad_entries.push(
        MinimisedPane {
            pane: Pane::new(3, "thread:dup-visible"),
            before: None,
            after: None,
            anchor: None,
        }
        .to_json(),
    );
    bad_entries.push(
        MinimisedPane { pane: Pane::new(20, SIDEBAR), before: None, after: None, anchor: None }
            .to_json(),
    );
    bad_entries.push(Value::String("corrupt".into()));
    map.insert("minimised".into(), Value::Array(bad_entries));
    let sanitized = Tiling::from_json(&Value::Object(map)).expect("workspace still loads");
    assert_eq!(sanitized.minimised_panes().len(), 1);
    assert_eq!(sanitized.minimised_panes()[0].pane.id, 10);
}

#[test]
fn rebase_renumbers_minimised_panes_and_anchors() {
    let mut t = three_panes();
    assert!(t.minimise_pane(10));
    let base = 1 << 20;
    let span = 1 << 20;
    t.rebase(base, span);
    let min = &t.minimised_panes()[0];
    assert!(min.pane.id > base && min.pane.id < base + span);
    let anchor = min.anchor.expect("anchor preserved");
    assert!(t.root.pane(anchor.neighbour).is_some(), "anchor neighbour renumbered to match tree");
    assert!(t.next_id > min.pane.id);
}

#[test]
fn moving_last_visible_pane_out_restores_a_minimised_pane_instead_of_losing_it() {
    let mut t = three_panes();
    assert!(t.minimise_pane(10));
    assert!(!t.is_last_pane(3), "workspace still has a minimised pane");
    t.remove_moved(3);
    assert!(t.minimised_panes().is_empty());
    assert_eq!(ids(&t), [2, 10]);
}

#[test]
fn bottom_bar_header_button_and_menu_render_expected_controls_and_status() {
    let mut t = three_panes();
    let catalog = CatalogIndex::default();
    let mut activity = HashMap::new();
    activity.insert(
        "wait".to_owned(),
        host::ThreadState {
            status: Some(EntryStatus { kind: StatusKind::Question, label: "Waiting".into() }),
            running: false,
            waiting: None,
            subthreads_working: 0,
            subthreads_waiting: None,
            idle_unseen: false,
        },
    );

    // Header tools show minimise on minimisable panes, never on sidebar or cramped panes.
    {
        let cx = empty_ctx(&t, &catalog, &activity);
        assert!(has_click(&t.tools(t.root.pane(3).unwrap(), &cx).into_nodes(), "tile-minimise:3"));
        assert!(has_click(
            &t.tools(t.root.pane(10).unwrap(), &cx).into_nodes(),
            "tile-minimise:10"
        ));
        assert!(!has_click(&t.tools(t.root.pane(2).unwrap(), &cx).into_nodes(), "tile-minimise:2"));

        let mut cramped = empty_ctx(&t, &catalog, &activity);
        cramped.widths = vec![(10, CRAMPED_BELOW - 1.)];
        assert!(!has_click(
            &t.tools(t.root.pane(10).unwrap(), &cramped).into_nodes(),
            "tile-minimise:10"
        ));
    }
    // Menu shows "Minimise pane" on an empty minimisable pane (skips picker host calls).
    {
        let mut empty_tree = three_panes();
        empty_tree.root.pane_mut(10).unwrap().show.clear();
        let cx = empty_ctx(&empty_tree, &catalog, &activity);
        assert!(has_click(
            &empty_tree.menu(empty_tree.root.pane(10).unwrap(), &cx).into_nodes(),
            "tile-minimise:10"
        ));
    }

    // No minimised panes => no bottom bar.
    let (el_before, _, _) = t.render((1200., 800.), false, false, 0, &catalog, Some(&activity));
    assert!(!has_id(&el_before.into_nodes(), "minimised-bar"));

    // Minimise multi-tab pane with a waiting hidden tab.
    {
        let p = t.root.pane_mut(10).unwrap();
        p.add_tab("thread:wait");
        p.add_tab("terminal:term-1");
        p.rename_tab(0, "Alpha");
        p.switch_tab(0);
    }
    assert!(t.minimise_pane(10));

    // Remaining sole content pane hides its header minimise button and menu item.
    {
        let cx = empty_ctx(&t, &catalog, &activity);
        assert!(!has_click(&t.tools(t.root.pane(3).unwrap(), &cx).into_nodes(), "tile-minimise:3"));
        let mut sole_empty = Tiling::default();
        sole_empty.root.pane_mut(3).unwrap().show.clear();
        let cx_empty = empty_ctx(&sole_empty, &catalog, &activity);
        assert!(!has_click(
            &sole_empty.menu(sole_empty.root.pane(3).unwrap(), &cx_empty).into_nodes(),
            "tile-minimise:3"
        ));
    }

    // Bottom bar appears with chip, +2 count, restore click, and close click.
    let (el_after, _, _) = t.render((1200., 800.), false, false, 0, &catalog, Some(&activity));
    let nodes = el_after.into_nodes();
    assert!(has_id(&nodes, "minimised-bar"));
    assert!(has_id(&nodes, "minimised-bar-scroll"));
    assert!(!has_text(&nodes, "Minimised"));
    assert!(has_text(&nodes, "Alpha"));
    assert!(has_text(&nodes, "+2"));
    assert!(has_click(&nodes, "tile-restore:10"));
    assert!(has_click(&nodes, "tile-minimised-close:10"));

    // Focus mode hides the bottom bar.
    t.focus_mode = true;
    let (el_focus, _, _) = t.render((1200., 800.), false, false, 0, &catalog, Some(&activity));
    assert!(!has_id(&el_focus.into_nodes(), "minimised-bar"));
}
