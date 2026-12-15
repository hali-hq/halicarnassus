use super::*;

/// Sidebar, a conversation (3, focused) and a pane with two tabs.
fn three_panes() -> Tiling {
    let mut t = Tiling::default();
    let mut p = tabbed(&["thread:x", "terminal:y"], 1);
    p.id = 10;
    assert!(t.add_beside(3, p, Axis::Horizontal, false));
    t.focus(3);
    t.focus_mode = true;
    t
}

#[test]
fn the_panes_focus_mode_hides_count_as_offscreen() {
    let t = three_panes();
    assert_eq!(t.focus_mode_pane(), Some(3));
    let mut hidden = t.hidden_references();
    hidden.sort();
    assert_eq!(hidden, ["terminal:y", "thread:x"]);
    // Pane 3 shows the active thread, which isn't a reference of its own.
    assert_eq!(t.references(), ["thread:x", "terminal:y"]);
}

#[test]
fn focus_mode_shows_the_pane_the_focus_moves_to() {
    let mut t = three_panes();
    t.focus(10);
    assert_eq!(t.focus_mode_pane(), Some(10));
    assert_eq!(t.hidden_references(), ["thread:x"]);
    // From the sidebar, the pane used last.
    t.focus(2);
    assert_eq!(t.focus_mode_pane(), Some(10));
}

#[test]
fn focus_mode_survives_a_reload() {
    let t = three_panes();
    let back = Tiling::from_json(&Value::parse(&t.to_json().to_string()).unwrap()).unwrap();
    assert!(back.in_focus_mode());
    let mut t = t;
    t.leave_focus_mode();
    assert!(!Tiling::from_json(&t.to_json()).unwrap().in_focus_mode());
}

#[test]
fn toggling_the_sidebar_leaves_focus_mode_with_it_shown() {
    let mut t = three_panes();
    t.toggle_sidebar();
    assert!(!t.in_focus_mode());
    assert!(t.showing(SIDEBAR).is_some());

    // Hidden before focus mode: it comes back.
    t.toggle_sidebar();
    assert!(t.showing(SIDEBAR).is_none());
    t.focus_mode = true;
    t.toggle_sidebar();
    assert!(!t.in_focus_mode());
    assert!(t.showing(SIDEBAR).is_some());
}

fn empty_ctx() -> Ctx<'static> {
    Ctx {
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
        panes: 3,
        focused: 3,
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

#[test]
fn pane_header_has_focus_mode_button_beside_splits() {
    let mut t = three_panes();
    t.leave_focus_mode();
    let cx = empty_ctx();
    assert!(has_click(&t.tools(t.root.pane(3).unwrap(), &cx).into_nodes(), "tile-focus-mode:3"));
    assert!(has_click(&t.tools(t.root.pane(10).unwrap(), &cx).into_nodes(), "tile-focus-mode:10"));
    // The sidebar is fixed, so its split and focus-mode buttons stay out of the header.
    assert!(!has_click(&t.tools(t.root.pane(2).unwrap(), &cx).into_nodes(), "tile-focus-mode:2"));
    // Cramped panes drop the split and focus-mode buttons too.
    let mut cramped = empty_ctx();
    cramped.widths = vec![(10, CRAMPED_BELOW - 1.)];
    assert!(!has_click(
        &t.tools(t.root.pane(10).unwrap(), &cramped).into_nodes(),
        "tile-focus-mode:10"
    ));
}

#[test]
fn focus_mode_top_bar_has_exit_button_and_action_leaves_focus_mode() {
    let mut t = three_panes();
    let mut cx = empty_ctx();
    let nodes = t.focus_mode_view(t.root.pane(3).unwrap(), 1200., &mut cx).into_nodes();
    assert!(has_click(&nodes, "tile-exit-focus-mode"));

    assert!(t.action("tile-exit-focus-mode"));
    assert!(!t.in_focus_mode());
    assert!(!t.action("tile-exit-focus-mode"));
    assert!(!t.action("tile-focus-mode:999"));
    assert!(!t.in_focus_mode());
}

#[test]
fn focus_mode_mounts_the_same_picker_slot_for_an_empty_pane() {
    let mut t = three_panes();
    let mut next = t.next_id;
    t.root.insert(3, Pane::new(11, ""), Axis::Horizontal, false, &mut next);
    let mut cx = empty_ctx();
    let nodes = t.focus_mode_view(t.root.pane(11).unwrap(), 1200., &mut cx).into_nodes();
    let spec = nodes
        .iter()
        .find_map(|n| match &n.kind {
            NodeKind::Slot(spec) => Some(spec),
            _ => None,
        })
        .expect("focus mode mounts the empty pane picker view");
    assert_eq!(spec.show, Ref::panel(PICKER).as_string());
    assert_eq!(spec.id, "pane-11");
    assert_eq!(spec.props, r#"{"pane":"11"}"#);
}

#[test]
fn focus_mode_makes_room_for_a_wider_conversation() {
    use crate::tiling::focus_mode::focus_max_w;
    // Nothing published, or a conversation narrower than the pane: as before.
    assert_eq!(focus_max_w(0.), 960.);
    assert_eq!(focus_max_w(760.), 960.);
    // Wider: the column and its padding (Medium, too, gets its padding now).
    assert_eq!(focus_max_w(960.), 1008.);
    assert_eq!(focus_max_w(1200.), 1248.);
    // Full: wider than any window, so the pane takes the window's width.
    assert!(focus_max_w(100_000.) > 10_000.);
}

#[test]
fn focus_mode_shows_the_unsaved_changes_card() {
    let mut t = three_panes();
    let mut cx = empty_ctx();
    let id = |n: &hal_sdk::Node| n.id.as_deref() == Some("tile-unsaved-3");
    let nodes = t.focus_mode_view(t.root.pane(3).unwrap(), 1200., &mut cx).into_nodes();
    assert!(!nodes.iter().any(id));
    t.unsaved = Some(crate::tiling::unsaved::Unsaved {
        pane: 3,
        show: "file:/work/a.txt".into(),
        path: "/work/a.txt".into(),
        phase: crate::tiling::unsaved::Phase::Asking,
    });
    let nodes = t.focus_mode_view(t.root.pane(3).unwrap(), 1200., &mut cx).into_nodes();
    assert!(nodes.iter().any(id), "the card asking about a.txt");
}
