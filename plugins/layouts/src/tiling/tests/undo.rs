use super::*;

/// Sidebar · (3 over (4 · 5)), with 3 showing some history, and odd sizes.
fn nested() -> Tiling {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(4), Axis::Vertical, false, &mut next);
    t.root.insert(4, conv(5), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    t.root.pane_mut(3).unwrap().navigate("file:/notes");
    let splits: Vec<u32> = t.ids().into_iter().filter(|id| t.root.pane(*id).is_none()).collect();
    for (ix, split) in splits.into_iter().enumerate() {
        let share = 0.3 + 0.1 * ix as f32;
        t.root.set_sizes(split, &[share, 1. - share]);
    }
    t
}

fn json(t: &Tiling) -> String {
    t.root.to_json().to_string()
}

#[test]
fn undo_puts_a_closed_pane_back_exactly_and_redo_closes_it_again() {
    let mut t = nested();
    let original = json(&t);
    // 3's split collapses, and 4 · 5 merges into the sidebar's.
    assert!(t.close_undoably(3));
    assert_eq!(ids(&t), [2, 4, 5]);
    assert_eq!(t.reopen(), Some(3));
    assert_eq!(json(&t), original, "same place, sizes and history");
    assert_eq!(t.focused, 3);
    assert_eq!(t.reclose(), Some((t.focused, false)));
    assert!(!t.has_pane(3));
    assert_eq!(t.reopen(), Some(3));
    assert_eq!(json(&t), original);
    assert_eq!(t.reopen(), None, "nothing more to reopen");
}

#[test]
fn undo_goes_back_through_several_closes() {
    let mut t = nested();
    let original = json(&t);
    assert!(t.close_undoably(5));
    assert!(t.close_undoably(3));
    assert_eq!(t.reopen(), Some(3));
    assert_eq!(t.reopen(), Some(5));
    assert_eq!(json(&t), original);
    // And redo forward again.
    assert!(t.reclose().is_some());
    assert!(t.reclose().is_some());
    assert_eq!(ids(&t), [2, 4]);
    assert_eq!(t.reclose(), None);
}

#[test]
fn undo_keeps_what_the_other_panes_show_now() {
    let mut t = nested();
    assert!(t.close_undoably(3));
    t.root.pane_mut(4).unwrap().navigate("terminal:x");
    t.reopen();
    assert_eq!(shows(&t), ["panel:hal.sidebar/threads", "file:/notes", "terminal:x", "thread:t5"]);
}

#[test]
fn after_the_panes_moved_it_goes_back_beside_its_neighbour() {
    let mut t = nested();
    assert!(t.close_undoably(5));
    // A new pane since: the tree can't go back as it was.
    let mut next = t.next_id;
    t.root.insert(3, conv(20), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    assert_eq!(t.reopen(), Some(5));
    let pane = t.root.pane(5).expect("back");
    assert_eq!(pane.show, "thread:t5");
    // Right of 4, as it was.
    let order = ids(&t);
    let at = |id| order.iter().position(|x| *x == id).unwrap();
    assert_eq!(at(5), at(4) + 1);
    // With its old neighbour gone too, it lands beside the pane commands act on.
    let mut t = nested();
    assert!(t.close_undoably(5));
    assert!(t.close_undoably(4));
    t.history.undo.remove(1);
    t.focus(3);
    assert_eq!(t.reopen(), Some(5));
    assert_eq!(ids(&t), [2, 3, 5]);
}

#[test]
fn undo_reopens_a_closed_tab_in_its_place() {
    let mut t = Tiling::default();
    *t.root.pane_mut(3).unwrap() = tabbed(&["a", "b", "c"], 1);
    t.root.pane_mut(3).unwrap().navigate("b2");
    let before = json(&t);
    assert!(t.close_tab_undoably(3, 1));
    assert_eq!(t.root.pane(3).unwrap().tab_shows(), ["a", "c"]);
    assert_eq!(t.reopen(), Some(3));
    assert_eq!(json(&t), before, "shown again, with its history");
    // A tab that wasn't shown comes back behind the shown one.
    assert!(t.close_tab_undoably(3, 2));
    t.reopen();
    assert_eq!(json(&t), before);
    // Redo finds it by what it shows, though the tabs moved.
    t.root.pane_mut(3).unwrap().move_tab(2, 0);
    assert_eq!(t.reclose(), Some((3, false)));
    assert_eq!(t.root.pane(3).unwrap().tab_shows(), ["a", "b2"]);
}

#[test]
fn a_tab_whose_pane_is_gone_comes_back_as_a_pane() {
    let mut t = nested();
    *t.root.pane_mut(3).unwrap() = tabbed(&["a", "b"], 0);
    assert!(t.close_tab_undoably(3, 1));
    t.close(3);
    let id = t.reopen().unwrap();
    assert!(id >= t.base() + 6, "a new pane: {id}");
    assert_eq!(t.root.pane(id).unwrap().show, "b");
    // Redo closes that pane.
    assert!(t.reclose().is_some());
    assert!(!t.has_pane(id));
}

#[test]
fn history_stays_bounded() {
    let mut t = nested();
    for _ in 0..30 {
        assert!(t.close_undoably(5));
        assert_eq!(t.reopen(), Some(5));
        t.forget_redo();
    }
    assert_eq!(t.history.undo.len(), 0);
    for _ in 0..30 {
        let mut next = t.next_id;
        let id = next;
        t.root.insert(3, conv(id), Axis::Horizontal, false, &mut next);
        t.next_id = next;
        t.close_undoably(id);
    }
    assert!(t.history.undo.len() <= 20);
}

#[test]
fn kept_references_are_what_back_and_forward_lead_to() {
    let mut t = nested();
    // Pane 3 moves on from `file:/notes` to a terminal: Back leads there.
    t.root.pane_mut(3).unwrap().navigate("terminal:term-1");
    let back = t.root.pane(3).unwrap().back.clone();
    assert!(back.iter().any(|r| r == "file:/notes"), "{back:?}");
    assert_eq!(t.kept_references(), back);
    // A closed pane's history goes with it, though ⌘Z could reopen it.
    assert!(t.close_undoably(3));
    assert!(t.kept_references().is_empty());
}

#[test]
fn the_users_closes_say_the_terminals_they_removed_and_nothing_else_does() {
    const T1: &str = "remote:0123456789abcdef:terminal:t1#ctx={}";
    const T2: &str = "terminal:t2";
    const T3: &str = "terminal:t3";
    crate::closing::take();
    let mut t = Tiling::of_panes(&[&[&["file:/a", T1], &[T2]], &[&[T3]], &[&["thread:x"]]]);
    let [first, second, _] = ids(&t)[..] else { panic!("three panes") };
    // A tab with T1 in its Back: closing it removes T1, and only that.
    assert!(t.close_tab_undoably(first, 0));
    assert_eq!(crate::closing::take(), [T1]);
    // Navigating away, and another plugin's close (ctrl-` too), say nothing.
    t.root.pane_mut(first).unwrap().navigate("file:/b");
    assert!(t.close_reference(T3));
    assert!(!t.has_pane(second));
    assert!(crate::closing::take().is_empty());
    // Closing the pane removes what's left in it, Back included.
    assert!(t.close_undoably(first));
    assert_eq!(crate::closing::take(), [T2]);
}
