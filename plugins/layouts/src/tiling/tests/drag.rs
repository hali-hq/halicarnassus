use super::*;

/// Sidebar (2) · 3 · 10 · 11, side by side.
fn three_panes() -> Tiling {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
    t.root.insert(10, conv(11), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    t
}

/// [`three_panes`], with 11 showing tabs t11 · t12 · t13 (t12 shown).
fn with_tabs() -> Tiling {
    let mut t = three_panes();
    let pane = t.root.pane_mut(11).unwrap();
    pane.add_tab("thread:t12");
    pane.add_tab("thread:t13");
    assert!(pane.switch_tab(1));
    t
}

fn state(payload: &str, over: Option<(&str, DropEdge)>) -> DragState {
    DragState {
        payload: payload.to_owned(),
        over: over.map(|(action, edge)| (action.to_owned(), edge)),
    }
}

/// What each pane shows, in reading order, with its tabs.
fn tabs_of(tree: &Tile) -> Vec<(u32, Vec<String>)> {
    let mut ids = Vec::new();
    tree.pane_ids(&mut ids);
    ids.iter()
        .map(|id| {
            let pane = tree.pane(*id).unwrap();
            (*id, pane.tab_shows().into_iter().map(str::to_owned).collect())
        })
        .collect()
}

#[test]
fn a_drag_is_a_pane_and_where_it_would_land() {
    let mut t = three_panes();
    let drag = |over| Some(MouseDrag { source: Source::Pane(10), over });
    // Picked up, before it's over a zone: at home.
    assert_eq!(t.mouse_drag(&state("pane:10", None)), drag(Over::Home));
    t.drag = drag(Over::Home);
    let over = |action, edge| t.mouse_drag(&state("pane:10", Some((action, edge))));
    assert_eq!(over("tile-drop:11", DropEdge::Right), drag(Over::Pane(11, DropEdge::Right)));
    assert_eq!(over("tab-strip:11", DropEdge::Top), drag(Over::Pane(11, DropEdge::Center)));
    assert_eq!(over("tile-drop-home", DropEdge::Center), drag(Over::Home));
    // Over something else of ours (a workspace tab): lifted out of here.
    assert_eq!(over("ws-drop:1", DropEdge::Left), drag(Over::Nothing));
    // Over no target at all (a gap): a drop leaves it, so nothing moves.
    assert_eq!(t.mouse_drag(&state("pane:10", None)), drag(Over::Home));
    // Over itself can't happen (its zone is gone), but means nothing.
    assert_eq!(over("tile-drop:10", DropEdge::Left), drag(Over::Nothing));
    // Not a pane of this tree, the sidebar, or a tab of a pane with one.
    assert_eq!(t.mouse_drag(&state("pane:99", None)), None);
    assert_eq!(t.mouse_drag(&state("pane:2", None)), None);
    assert_eq!(t.mouse_drag(&state("tab:3:0", None)), None);
}

#[test]
fn a_tab_is_where_it_is_until_it_is_over_a_pane() {
    let t = with_tabs();
    let drag = |over| Some(MouseDrag { source: Source::Tab(11, 2), over });
    let over = |action, edge| t.mouse_drag(&state("tab:11:2", Some((action, edge))));
    // Over a strip (its own, to reorder), its own strip's empty end (its
    // home zone), its own pane's centre, nothing.
    assert_eq!(over("tab-drop:11:0", DropEdge::Left), drag(Over::Home));
    assert_eq!(over("tile-drop-home", DropEdge::Top), drag(Over::Home));
    assert_eq!(over("tile-drop:11", DropEdge::Center), drag(Over::Home));
    assert_eq!(t.mouse_drag(&state("tab:11:2", None)), drag(Over::Home));
    // Beside its own pane, or any other pane's edges and centre.
    assert_eq!(over("tile-drop:11", DropEdge::Top), drag(Over::Pane(11, DropEdge::Top)));
    assert_eq!(over("tile-drop:3", DropEdge::Center), drag(Over::Pane(3, DropEdge::Center)));
    assert_eq!(t.mouse_drag(&state("tab:11:3", None)), None);
}

#[test]
fn at_home_nothing_has_moved() {
    let mut t = three_panes();
    t.drag = Some(MouseDrag { source: Source::Pane(10), over: Over::Home });
    let dragged = t.dragged().unwrap();
    assert_eq!(dragged.glass, Some(10));
    assert_eq!(dragged.tree.rects(), t.root.rects());
}

#[test]
fn while_over_nothing_the_pane_is_lifted_out() {
    let mut t = three_panes();
    t.drag = Some(MouseDrag { source: Source::Pane(10), over: Over::Nothing });
    let dragged = t.dragged().unwrap();
    assert_eq!(dragged.glass, None);
    let mut left = Vec::new();
    dragged.tree.pane_ids(&mut left);
    assert_eq!(left, vec![2, 3, 11]);
}

const EDGES: [DropEdge; 5] =
    [DropEdge::Left, DropEdge::Right, DropEdge::Top, DropEdge::Bottom, DropEdge::Center];

#[test]
fn what_a_pane_drag_shows_is_what_dropping_it_does() {
    for edge in EDGES {
        for (pane, target) in [(10, 3), (10, 11), (3, 11), (11, 3)] {
            let mut t = three_panes();
            t.drag = Some(MouseDrag { source: Source::Pane(pane), over: Over::Pane(target, edge) });
            let shown = t.dragged().unwrap();
            // The glass is on the pane it lands in: itself beside the
            // target, or the target it merges into.
            let glass = if edge == DropEdge::Center { target } else { pane };
            assert_eq!(shown.glass, Some(glass), "{pane} onto {target} {edge:?}");
            t.drop_pane(pane, target, edge);
            assert_eq!(shown.tree.rects(), t.root.rects(), "{pane} onto {target} {edge:?}");
            assert_eq!(tabs_of(&shown.tree), tabs_of(&t.root), "{pane} onto {target} {edge:?}");
        }
    }
}

#[test]
fn what_a_tab_drag_shows_is_what_dropping_it_does() {
    for edge in EDGES {
        for target in [3, 10, 11] {
            let mut t = with_tabs();
            let over = if target == 11 && edge == DropEdge::Center {
                Over::Home
            } else {
                Over::Pane(target, edge)
            };
            t.drag = Some(MouseDrag { source: Source::Tab(11, 2), over });
            let shown = t.dragged().unwrap();
            let moved = t.drop_tab_out((11, 2), target, edge);
            assert_eq!(moved, over != Over::Home, "onto {target} {edge:?}");
            assert_eq!(shown.tree.rects(), t.root.rects(), "onto {target} {edge:?}");
            assert_eq!(tabs_of(&shown.tree), tabs_of(&t.root), "onto {target} {edge:?}");
        }
    }
}

#[test]
fn a_tab_dropped_beside_a_pane_is_a_pane_of_its_own() {
    let mut t = with_tabs();
    assert!(t.drop_tab_out((11, 2), 3, DropEdge::Left));
    let tabs = tabs_of(&t.root);
    let shows = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    // A new pane, left of 3.
    assert!(![2, 3, 10, 11].contains(&tabs[1].0));
    assert_eq!(tabs[1].1, shows(&["thread:t13"]));
    assert_eq!(tabs[2], (3, shows(&["thread:"])));
    assert_eq!(tabs[4], (11, shows(&["thread:t11", "thread:t12"])));
    // On a pane's centre: one of its tabs, shown.
    let mut t = with_tabs();
    assert!(t.drop_tab_out((11, 0), 10, DropEdge::Center));
    let ten = t.root.pane(10).unwrap();
    assert_eq!(ten.tab_shows(), ["thread:t10", "thread:t11"]);
    assert_eq!(ten.current_tab(), 1);
    // Into another pane's strip, where it was dropped.
    let mut t = with_tabs();
    assert!(t.drop_tab_into((11, 1), 10, 0, false));
    assert_eq!(t.root.pane(10).unwrap().tab_shows(), ["thread:t12", "thread:t10"]);
    assert_eq!(t.root.pane(11).unwrap().tab_shows(), ["thread:t11", "thread:t13"]);
}

#[test]
fn the_zones_are_the_panes_without_the_dragged_one_and_its_home() {
    let t = three_panes();
    let targets = |el: El| {
        let mut out: Vec<_> = el
            .into_nodes()
            .iter()
            .flat_map(|n| n.on.iter())
            .filter(|h| h.event == EventKind::Drop)
            .map(|h| h.action.clone())
            .collect();
        out.sort();
        out
    };
    assert_eq!(
        targets(t.drag_zones(Source::Pane(10), true).unwrap()),
        [
            "tab-strip:11",
            "tab-strip:3",
            "tile-drop-home",
            "tile-drop:11",
            "tile-drop:2",
            "tile-drop:3"
        ]
    );
    // A tab: every pane, its own too, its strip as its home, and other
    // non-sidebar panes' headers.
    assert_eq!(
        targets(t.drag_zones(Source::Tab(11, 0), true).unwrap()),
        [
            "tab-strip:10",
            "tab-strip:3",
            "tile-drop-home",
            "tile-drop:10",
            "tile-drop:11",
            "tile-drop:2",
            "tile-drop:3",
        ]
    );
}

#[test]
fn dropping_a_pane_onto_another_merges_its_tabs_and_removes_it() {
    // Multi-tab pane (11: t11 · [t12] · t13) dropped onto pane 10's header.
    let mut t = with_tabs();
    let changed = t.handle(&UiEvent::Dropped(DropInfo {
        action: "tab-strip:10".into(),
        payload: "pane:11".into(),
        edge: DropEdge::Top,
    }));
    assert!(changed);
    assert_eq!(ids(&t), vec![2, 3, 10]);
    let ten = t.root.pane(10).unwrap();
    assert_eq!(ten.tab_shows(), ["thread:t10", "thread:t11", "thread:t12", "thread:t13"]);
    // The dragged pane's active tab (t12) stays shown.
    assert_eq!(ten.current_tab(), 2);
    assert_eq!(ten.show, "thread:t12");
    assert_eq!(t.focused(), 10);
    // Sidebar refuses pane merges, both as preview and on drop.
    let mut t = three_panes();
    t.drag = Some(MouseDrag { source: Source::Pane(10), over: Over::Pane(2, DropEdge::Center) });
    let shown = t.dragged().unwrap();
    assert_eq!(shown.glass, None);
    assert_eq!(shown.tree.rects(), t.root.rects());
    assert!(!t.drop_pane(10, 2, DropEdge::Center));
    assert_eq!(ids(&t), vec![2, 3, 10, 11]);
}

#[test]
fn vertical_stack_keeps_bottom_panes_header_zone_disjoint_from_home() {
    // Pane 3 stacked vertically above pane 10 (no sidebar): zones follow
    // `self.root`, so 3's tile is HOME_DROP and 10 keeps its own `tab-strip:10`
    // and `tile-drop:10` in the bottom half without overlapping 3's home.
    let mut t = Tiling::default();
    t.close(2);
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Vertical, false, &mut next);
    t.next_id = next;
    let mut targets: Vec<_> = t
        .drag_zones(Source::Pane(3), true)
        .unwrap()
        .into_nodes()
        .iter()
        .flat_map(|n| n.on.iter())
        .filter(|h| h.event == EventKind::Drop)
        .map(|h| h.action.clone())
        .collect();
    targets.sort();
    assert_eq!(targets, ["tab-strip:10", "tile-drop-home", "tile-drop:10"]);
}

#[test]
fn the_sidebar_takes_no_tab() {
    let mut t = with_tabs();
    assert!(!t.drop_tab_out((11, 0), 2, DropEdge::Center));
    // Beside it is fine: a pane of its own.
    assert!(t.drop_tab_out((11, 0), 2, DropEdge::Right));
}

#[test]
fn leaving_the_workspace_forgets_the_drag() {
    // A pane dropped on another workspace's tab: the drag's end goes to
    // the workspace on screen by then.
    let mut t = three_panes();
    t.drag = Some(MouseDrag { source: Source::Pane(10), over: Over::Nothing });
    t.settle();
    assert_eq!(t.drag, None);
}

#[test]
fn while_something_is_dragged_the_panes_take_no_drops_of_their_own() {
    let t = with_tabs();
    let cx = |dragging| Ctx {
        catalog: &render::EMPTY_CATALOG,
        recent: OnceCell::new(),
        active: OnceCell::new(),
        threads: OnceCell::new(),
        shared_activity: None,
        activity: OnceCell::from(HashMap::new()),
        projects: OnceCell::new(),
        now: OnceCell::new(),
        computers: OnceCell::from(hal_sdk::remote::Computers::default()),
        computer_titles: OnceCell::new(),
        own: None,
        incoming_reference: None,
        open: Vec::new(),
        panes: 4,
        focused: 3,
        ghost: None,
        widths: Vec::new(),
        glow: None,
        bare: false,
        numbered: Vec::new(),
        workspace: 0,
        dragging,
    };
    let drops = |dragging| {
        let pane = t.root.pane(11).unwrap();
        t.pane(pane, false, false, &cx(dragging))
            .into_nodes()
            .iter()
            .flat_map(|n| n.on.iter())
            .filter(|h| h.event == EventKind::Drop)
            .count()
    };
    // The pane and each of its three tabs.
    assert_eq!(drops(None), 4);
    assert_eq!(drops(Some(Source::Pane(10))), 0);
    // A tab still lands in a strip.
    assert_eq!(drops(Some(Source::Tab(11, 0))), 3);
}

#[test]
fn a_thread_dragged_in_previews_where_it_would_go() {
    let mut t = Tiling::default();
    *t.root.pane_mut(3).unwrap() = conv(3);
    let over = |t: &mut Tiling, target, edge| {
        t.ref_hover =
            Some(RefHover { reference: "thread:b".into(), over: RefOver::Pane(target, edge) });
    };
    // An edge: a new pane beside it, under glass, as the drop would put it.
    over(&mut t, 3, DropEdge::Right);
    let dragged = t.dragged().expect("a preview");
    let glass = dragged.glass.expect("glass");
    assert_eq!(dragged.tree.pane(glass).unwrap().show, "thread:b");
    let mut order = Vec::new();
    dragged.tree.pane_ids(&mut order);
    assert_eq!(order, vec![2, 3, glass], "right of the pane it's over");
    assert_eq!(ids(&t), vec![2, 3], "only a preview");
    // The centre becomes a tab, as over the header (`from_host` says so):
    // the panes stay put.
    let hover = |over: &str, edge| {
        RefHover::from_host(ReferenceHover {
            reference: "thread:b".into(),
            over: over.into(),
            edge,
        })
    };
    let centre = hover("tile-drop:3", DropEdge::Center).unwrap();
    assert_eq!(centre.over, RefOver::Strip(3));
    assert_eq!(
        hover("tile-drop:3", DropEdge::Left).unwrap().over,
        RefOver::Pane(3, DropEdge::Left)
    );
    assert_eq!(hover("tab-strip:3", DropEdge::Bottom).unwrap().over, RefOver::Strip(3));
    t.ref_hover = Some(centre);
    assert!(t.dragged().is_none());
    assert_eq!(t.incoming_tab(t.root.pane(3).unwrap()), Some("thread:b"));
    // The sidebar takes no tab.
    t.ref_hover = Some(RefHover { reference: "thread:b".into(), over: RefOver::Strip(2) });
    assert_eq!(t.incoming_tab(t.root.pane(2).unwrap()), None);
    assert!(!t.put_dropped(2, "thread:b", None));
    // Over a header it becomes a tab instead: the panes stay put.
    t.ref_hover = Some(RefHover { reference: "thread:b".into(), over: RefOver::Strip(3) });
    assert!(t.dragged().is_none());
}
