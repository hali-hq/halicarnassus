use super::*;

#[test]
fn tabs_open_switch_and_keep_their_history() {
    let mut p = Pane::new(3, "a");
    p.navigate("a2");
    p.add_tab("b");
    assert_eq!(p.tab_shows(), ["a2", "b"]);
    assert_eq!(p.current_tab(), 1);
    // A new tab goes right after the shown one.
    p.switch_tab(0);
    p.add_tab("c");
    assert_eq!(p.tab_shows(), ["a2", "c", "b"]);
    // Each tab keeps its own back/forward.
    p.switch_tab(0);
    assert_eq!(p.show, "a2");
    assert!(p.step(false, |_| true));
    assert_eq!(p.show, "a");
    p.switch_tab(2);
    assert!(!p.can_step(false));
    p.switch_tab(0);
    assert!(p.can_step(true));
}

#[test]
fn closing_a_tab_shows_the_next_else_the_one_before() {
    let mut p = tabbed(&["a", "b", "c"], 1);
    assert!(p.close_tab(1));
    assert_eq!((p.tab_shows(), p.show.as_str()), (vec!["a", "c"], "c"));
    assert!(p.close_tab(1));
    assert_eq!((p.tab_shows(), p.show.as_str()), (vec!["a"], "a"));
    assert!(!p.close_tab(0), "the last tab stays");
    // Closing one before the shown one keeps showing it.
    let mut p = tabbed(&["a", "b", "c"], 2);
    assert!(p.close_tab(0));
    assert_eq!((p.tab_shows(), p.current_tab()), (vec!["b", "c"], 1));
}

#[test]
fn moving_tabs_keeps_the_shown_one() {
    for from in 0..4 {
        for to in 0..4 {
            for at in 0..4 {
                let mut p = tabbed(&["a", "b", "c", "d"], at);
                let shown = p.show.clone();
                p.move_tab(from, to);
                let mut want = vec!["a", "b", "c", "d"];
                let tab = want.remove(from);
                want.insert(to, tab);
                assert_eq!(p.tab_shows(), want, "{from}→{to} showing {at}");
                assert_eq!(p.show, shown);
                assert_eq!(p.tab_shows()[p.current_tab()], shown);
            }
        }
    }
}

#[test]
fn dropping_a_tab_on_another_lands_beside_it() {
    // a b c d, dragging a: onto c's right half → b c a d.
    let mut p = tabbed(&["a", "b", "c", "d"], 0);
    p.move_tab(0, drop_place(0, 2, DropEdge::Right));
    assert_eq!(p.tab_shows(), ["b", "c", "a", "d"]);
    // d onto b's left half → a d b c.
    let mut p = tabbed(&["a", "b", "c", "d"], 0);
    p.move_tab(3, drop_place(3, 1, DropEdge::Left));
    assert_eq!(p.tab_shows(), ["a", "d", "b", "c"]);
}

#[test]
fn hidden_tabs_can_go_without_touching_the_shown_one() {
    let mut p = tabbed(&["x", "a", "x", "b"], 3);
    assert!(p.retain_hidden_tabs(|s| s != "x"));
    assert_eq!((p.tab_shows(), p.show.as_str()), (vec!["a", "b"], "b"));
}

#[test]
fn closing_a_reference_closes_its_tabs_first() {
    let mut t = Tiling::default();
    *t.root.pane_mut(3).unwrap() = { let mut p = tabbed(&["thread:a", "terminal:c"], 0); p.id = 3; p };
    // Only the sidebar and this pane: its tab goes, the pane stays.
    assert!(t.close_reference("terminal:c"));
    assert_eq!(t.root.pane(3).unwrap().tab_shows(), ["thread:a"]);
    // The shown tab goes too, quietly (no host calls), and the next one shows.
    *t.root.pane_mut(3).unwrap() = { let mut p = tabbed(&["thread:a", "terminal:c", "file:/d"], 1); p.id = 3; p };
    assert!(t.close_reference("terminal:c"));
    let p = t.root.pane(3).unwrap();
    assert_eq!((p.tab_shows(), p.show.as_str()), (vec!["thread:a", "file:/d"], "file:/d"));
    // A pane's last tab isn't closed by it (the pane is, when it isn't the last).
    assert!(!t.close_reference("thread:x"));
}
