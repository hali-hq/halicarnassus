use super::*;

#[test]
fn closing_a_new_pane_straight_away_puts_the_sizes_back() {
    let mut t = Tiling::default();
    t.root.set_sizes(1, &[0.25, 0.75]);
    let start = sizes(&t);
    // Same axis (a sibling), across (a nested split), and ⌘P's ghost.
    for axis in [Axis::Horizontal, Axis::Vertical] {
        let new = t.next_id;
        t.next_id += 1;
        assert!(t.add_beside(3, conv(new), axis, false));
        assert_ne!(sizes(&t), start);
        t.close(new);
        assert_eq!(sizes(&t), start);
    }
    t.ghost = Some(Spot::Edge { axis: Axis::Horizontal, before: false, share: 0.3 });
    let new = t.place_ghost().unwrap();
    t.close(new);
    assert_eq!(sizes(&t), start);

    // Resized in between: the new sizes stand.
    t.add_beside(3, conv(20), Axis::Horizontal, false);
    let new = 20;
    t.root.set_sizes(1, &[0.2, 0.5, 0.3]);
    t.close(new);
    assert_ne!(sizes(&t), start);

    // Another pane added since: closing the first one doesn't restore.
    let mut t = Tiling::default();
    t.add_beside(3, conv(20), Axis::Horizontal, false);
    t.add_beside(3, conv(21), Axis::Horizontal, false);
    t.close(20);
    assert_ne!(sizes(&t), sizes(&Tiling::default()));
}

/// A pane's [left, top, width, height], unrounded.
fn exact(t: &Tiling, id: u32) -> [f32; 4] {
    let [x0, y0, x1, y1] = t.root.rects().into_iter().find(|(p, _)| *p == id).unwrap().1;
    [x0, y0, x1 - x0, y1 - y0]
}

/// Sidebar 2 · 3 · 10 · 11, side by side, focused on `focus`.
fn four_columns(focus: u32) -> Tiling {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
    t.root.insert(10, conv(11), Axis::Horizontal, false, &mut next);
    t.focus(focus);
    t
}

#[test]
fn resize_keys_move_a_boundary_the_arrows_way() {
    // The right-hand pane: ← moves its left edge left (wider), → moves
    // that same edge right (narrower): the window's edge is to its right.
    let mut t = four_columns(11);
    let [x, _, w, _] = exact(&t, 11);
    let w10 = exact(&t, 10)[2];
    assert!(t.move_boundary(Dir::Left, RESIZE_STEP));
    assert!(near(exact(&t, 11)[0], x - RESIZE_STEP) && near(exact(&t, 11)[2], w + RESIZE_STEP));
    assert!(near(exact(&t, 10)[2], w10 - RESIZE_STEP), "the neighbour gives the room");
    assert!(t.move_boundary(Dir::Right, RESIZE_STEP));
    assert!(near(exact(&t, 11)[0], x) && near(exact(&t, 11)[2], w));
    assert!(t.move_boundary(Dir::Right, RESIZE_STEP));
    assert!(near(exact(&t, 11)[2], w - RESIZE_STEP), "→ again: narrower");

    // The left-hand pane (the sidebar): → wider, ← narrower.
    let mut t = four_columns(2);
    let w = exact(&t, 2)[2];
    assert!(t.move_boundary(Dir::Right, RESIZE_STEP));
    assert!(near(exact(&t, 2)[2], w + RESIZE_STEP));
    assert!(t.move_boundary(Dir::Left, RESIZE_STEP));
    assert!(near(exact(&t, 2)[2], w));
    assert!(t.move_boundary(Dir::Left, RESIZE_STEP));
    assert!(near(exact(&t, 2)[2], w - RESIZE_STEP));

    // A middle pane grows either way, taking from the neighbour that side.
    let mut t = four_columns(10);
    let ([x, _, w, _], w3, w11) = (exact(&t, 10), exact(&t, 3)[2], exact(&t, 11)[2]);
    assert!(t.move_boundary(Dir::Left, RESIZE_STEP));
    assert!(near(exact(&t, 10)[0], x - RESIZE_STEP) && near(exact(&t, 3)[2], w3 - RESIZE_STEP));
    assert!(t.move_boundary(Dir::Right, RESIZE_STEP));
    assert!(near(exact(&t, 10)[2], w + 2. * RESIZE_STEP) && near(exact(&t, 11)[2], w11 - RESIZE_STEP));
}

#[test]
fn resize_keys_move_a_boundary_vertically() {
    // 3 over 10 over 11, beside the sidebar.
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Vertical, false, &mut next);
    t.root.insert(10, conv(11), Axis::Vertical, false, &mut next);
    // The bottom pane: ↑ taller, ↓ back, ↓ shorter.
    t.focus(11);
    let [_, y, _, h] = exact(&t, 11);
    assert!(t.move_boundary(Dir::Up, RESIZE_STEP));
    assert!(near(exact(&t, 11)[1], y - RESIZE_STEP) && near(exact(&t, 11)[3], h + RESIZE_STEP));
    assert!(t.move_boundary(Dir::Down, RESIZE_STEP));
    assert!(near(exact(&t, 11)[3], h));
    assert!(t.move_boundary(Dir::Down, RESIZE_STEP));
    assert!(near(exact(&t, 11)[3], h - RESIZE_STEP));
    // The top pane: ↓ taller, ↑ shorter.
    t.focus(3);
    let h = exact(&t, 3)[3];
    assert!(t.move_boundary(Dir::Down, RESIZE_STEP));
    assert!(near(exact(&t, 3)[3], h + RESIZE_STEP));
    assert!(t.move_boundary(Dir::Up, RESIZE_STEP));
    assert!(t.move_boundary(Dir::Up, RESIZE_STEP));
    assert!(near(exact(&t, 3)[3], h - RESIZE_STEP));
    // The middle one grows both ways.
    t.focus(10);
    let h = exact(&t, 10)[3];
    assert!(t.move_boundary(Dir::Up, RESIZE_STEP));
    assert!(t.move_boundary(Dir::Down, RESIZE_STEP));
    assert!(near(exact(&t, 10)[3], h + 2. * RESIZE_STEP));
}

#[test]
fn resize_keys_take_the_boundary_next_to_the_pane_in_nested_splits() {
    // Sidebar 2 · [3 over (10 · 11)]: 10 is the lower-left pane, 11 the
    // lower-right one.
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Vertical, false, &mut next);
    t.root.insert(10, conv(11), Axis::Horizontal, false, &mut next);
    // 10 + ←: its neighbour on the left is the sidebar, in the outer
    // split: that boundary moves, the inner one stays.
    t.focus(10);
    let (x10, w2, row) = (exact(&t, 10)[0], exact(&t, 2)[2], sizes(&t));
    assert!(t.move_boundary(Dir::Left, RESIZE_STEP));
    assert!(near(exact(&t, 2)[2], w2 - RESIZE_STEP) && near(exact(&t, 10)[0], x10 - RESIZE_STEP));
    assert_eq!(sizes(&t)[2..], row[2..], "the inner splits keep their shares");
    assert!(near(exact(&t, 3)[0], x10 - RESIZE_STEP), "the pane above moves with it");
    // 10 + →: the inner boundary, next to it.
    let x11 = exact(&t, 11)[0];
    assert!(t.move_boundary(Dir::Right, RESIZE_STEP));
    assert!(near(exact(&t, 11)[0], x11 + RESIZE_STEP));
    assert!(near(exact(&t, 2)[2], w2 - RESIZE_STEP), "the outer boundary stays");
    // 11 + →: the window's edge: its left edge (the inner boundary) moves right.
    t.focus(11);
    let w = exact(&t, 11)[2];
    assert!(t.move_boundary(Dir::Right, RESIZE_STEP));
    assert!(near(exact(&t, 11)[2], w - RESIZE_STEP));
    // 11 + ↓: the window's bottom edge: its top edge (between 3 and the
    // row) moves down, and 10 with it.
    let (h, h10) = (exact(&t, 11)[3], exact(&t, 10)[3]);
    assert!(t.move_boundary(Dir::Down, RESIZE_STEP));
    assert!(near(exact(&t, 11)[3], h - RESIZE_STEP) && near(exact(&t, 10)[3], h10 - RESIZE_STEP));
    assert!(t.move_boundary(Dir::Up, RESIZE_STEP));
    assert!(near(exact(&t, 11)[3], h), "and back");
}

#[test]
fn resize_keys_stop_at_the_minimum_and_the_window() {
    // Sidebar 2 · (3 over 10).
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Vertical, false, &mut next);
    t.focus(3);
    for _ in 0..40 {
        t.move_boundary(Dir::Up, RESIZE_STEP);
    }
    assert!(near(exact(&t, 3)[3], MIN_SHARE));
    assert!(!t.move_boundary(Dir::Up, RESIZE_STEP), "nothing left to move");
    for _ in 0..40 {
        t.move_boundary(Dir::Down, RESIZE_STEP);
    }
    assert!(near(exact(&t, 10)[3], MIN_SHARE), "nor below the minimum for the neighbour");
    assert!(!t.move_boundary(Dir::Down, RESIZE_STEP));
    // A pane alone along an axis has no boundary there.
    let mut t = Tiling::default();
    t.focus(3);
    assert!(!t.move_boundary(Dir::Up, RESIZE_STEP));
    assert!(!t.move_boundary(Dir::Down, RESIZE_STEP));
}

#[test]
fn resize_keys_light_the_boundary_they_moved() {
    let mut t = four_columns(11);
    assert!(t.move_boundary(Dir::Left, RESIZE_STEP));
    let flash = t.flash.expect("lit");
    assert_eq!((flash.split, flash.boundary), (1, 2));
    // An older timer doesn't put out a newer flash.
    assert!(t.move_boundary(Dir::Left, RESIZE_STEP));
    t.handle(&UiEvent::Timer(format!("tile-flash:{}", flash.generation)));
    assert!(t.flash.is_some());
    t.handle(&UiEvent::Timer(format!("tile-flash:{}", flash.generation + 1)));
    assert!(t.flash.is_none());
}

#[test]
fn sidebar_hides_and_comes_back_at_its_width() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    t.root.set_sizes(1, &[0.3, 0.35, 0.35]);
    t.toggle_sidebar();
    assert_eq!(ids(&t), vec![3, 10]);
    t.toggle_sidebar();
    assert_eq!(ids(&t)[1..], [3, 10]);
    assert_eq!(t.root.pane(ids(&t)[0]).unwrap().show, SIDEBAR);
    let (w, _) = t.root.extent(ids(&t)[0]).unwrap();
    assert!((w - 0.3).abs() < 1e-5, "{w}");
}

#[test]
fn equalize_counts_nested_panes_and_keeps_the_sidebar() {
    // Sidebar · a · (b over (c | d)).
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
    t.root.insert(10, conv(11), Axis::Vertical, false, &mut next);
    t.root.insert(11, conv(12), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    t.root.set_sizes(1, &[0.25, 0.6, 0.15]);
    assert!(t.equalize());
    let w = |id| t.root.extent(id).unwrap().0;
    let h = |id| t.root.extent(id).unwrap().1;
    assert!(near(w(2), 0.25));
    // a's column holds one pane across, the other two: a, c and d as wide.
    assert!(near(w(3), 0.25) && near(w(11), 0.25) && near(w(12), 0.25));
    assert!(near(w(10), 0.5));
    assert!(near(h(10), 0.5) && near(h(11), 0.5));
    // Already equal: nothing to do.
    assert!(!t.equalize());
}

#[test]
fn flipping_turns_the_split_and_keeps_the_sidebar_docked() {
    let mut t = Tiling::default();
    // Sidebar and one pane: nothing to flip.
    assert!(!t.flip_split());
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    t.focus(3);
    // Sidebar · a · b → sidebar · (a over b).
    assert!(t.flip_split());
    assert_eq!(
        arrangement_of(&t),
        Arrangement::Split(Axis::Horizontal, vec![
            Arrangement::Pane(2),
            Arrangement::Split(Axis::Vertical, vec![Arrangement::Pane(3), Arrangement::Pane(10)]),
        ])
    );
    assert!(near(t.root.extent(2).unwrap().0, 0.2));
    assert!(near(t.root.extent(3).unwrap().1, 0.5));
    // And back.
    assert!(t.flip_split());
    assert_eq!(
        arrangement_of(&t),
        Arrangement::Split(Axis::Horizontal, vec![Arrangement::Pane(2), Arrangement::Pane(3), Arrangement::Pane(10)])
    );
    assert!(near(t.root.extent(3).unwrap().0, 0.4) && near(t.root.extent(2).unwrap().0, 0.2));
}
