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
        Arrangement::Split(
            Axis::Horizontal,
            vec![
                Arrangement::Pane(2),
                Arrangement::Split(
                    Axis::Vertical,
                    vec![Arrangement::Pane(3), Arrangement::Pane(10)]
                ),
            ]
        )
    );
    assert!(near(t.root.extent(2).unwrap().0, 0.2));
    assert!(near(t.root.extent(3).unwrap().1, 0.5));
    // And back.
    assert!(t.flip_split());
    assert_eq!(
        arrangement_of(&t),
        Arrangement::Split(
            Axis::Horizontal,
            vec![Arrangement::Pane(2), Arrangement::Pane(3), Arrangement::Pane(10)]
        )
    );
    assert!(near(t.root.extent(3).unwrap().0, 0.4) && near(t.root.extent(2).unwrap().0, 0.2));
}
