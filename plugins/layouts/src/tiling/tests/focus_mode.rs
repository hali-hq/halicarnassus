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
