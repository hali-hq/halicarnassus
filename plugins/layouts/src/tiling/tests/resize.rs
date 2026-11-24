use super::*;

/// A pane's [left, top, width, height], unrounded.
fn exact(t: &Tiling, id: u32) -> [f32; 4] {
    let [x0, y0, x1, y1] = t
        .root
        .rects()
        .into_iter()
        .find(|(p, _)| *p == id)
        .unwrap()
        .1;
    [x0, y0, x1 - x0, y1 - y0]
}

/// Sidebar 2 · 3 · 10 · 11, side by side (split 1), focused on `focus`.
fn four_columns(focus: u32) -> Tiling {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root
        .insert(3, conv(10), Axis::Horizontal, false, &mut next);
    t.root
        .insert(10, conv(11), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    t.focus(focus);
    t
}

/// Four panes meeting in the middle: 3 · 10 (split 2) over 11 · 12
/// (split 5), stacked in split 1.
fn cross(focus: u32) -> Tiling {
    let mut t = Tiling::default();
    let row = |id, a, b| Tile::Split {
        id,
        axis: Axis::Horizontal,
        sizes: vec![0.5, 0.5],
        children: vec![Tile::Pane(conv(a)), Tile::Pane(conv(b))],
    };
    t.root = Tile::Split {
        id: 1,
        axis: Axis::Vertical,
        sizes: vec![0.5, 0.5],
        children: vec![row(2, 3, 10), row(5, 11, 12)],
    };
    t.next_id = 13;
    t.focus(focus);
    t
}

fn edge(split: u32, boundary: usize) -> Edge {
    Edge { split, boundary }
}

/// The selected divider, if it's one divider.
fn selected_edge(t: &Tiling) -> Option<Edge> {
    match t.resize.as_ref()?.selected {
        Selected::Edge { edge, .. } => Some(edge),
        Selected::Junction(_) => None,
    }
}

fn selected_junction(t: &Tiling) -> Option<Vec<Edge>> {
    match &t.resize.as_ref()?.selected {
        Selected::Junction(edges) => Some(edges.clone()),
        Selected::Edge { .. } => None,
    }
}

#[test]
fn the_keys_select_an_edge_then_the_arrows_move_it_either_way() {
    // A middle pane: ⌃⌘→ selects its right edge without moving it, and ←
    // then makes it narrower (the old keys could only grow it).
    let mut t = four_columns(10);
    let before = sizes(&t);
    assert!(t.select_edge(Dir::Right));
    assert!(t.resizing());
    assert_eq!(sizes(&t), before, "selecting moves nothing");
    assert_eq!(selected_edge(&t), Some(edge(1, 2)));
    let ([x, _, w, _], w11) = (exact(&t, 10), exact(&t, 11)[2]);
    assert!(t.resize_key("left"));
    assert!(near(exact(&t, 10)[2], w - RESIZE_STEP) && near(exact(&t, 10)[0], x));
    assert!(
        near(exact(&t, 11)[2], w11 + RESIZE_STEP),
        "the neighbour takes the room"
    );
    assert!(t.resize_key("right"));
    assert!(t.resize_key("right"));
    assert!(near(exact(&t, 10)[2], w + RESIZE_STEP));
    // ⇧: further.
    assert!(t.resize_key("shift-left"));
    assert!(near(
        exact(&t, 10)[2],
        w + RESIZE_STEP - BIG_STEPS * RESIZE_STEP
    ));
    // ⌃⌘← in the mode: its left edge instead.
    assert!(t.select_edge(Dir::Left));
    assert_eq!(selected_edge(&t), Some(edge(1, 1)));
    let w3 = exact(&t, 3)[2];
    assert!(t.resize_key("right"));
    assert!(near(exact(&t, 10)[0], x + RESIZE_STEP) && near(exact(&t, 3)[2], w3 + RESIZE_STEP));
    // Along a divider with no junction on it: nothing.
    assert!(!t.resize_key("up"));
    assert_eq!(selected_edge(&t), Some(edge(1, 1)));
}

#[test]
fn there_is_no_edge_to_select_along_the_window() {
    let mut t = four_columns(11);
    assert!(!t.select_edge(Dir::Right));
    assert!(!t.select_edge(Dir::Up));
    assert!(!t.resizing());
    assert!(t.select_edge(Dir::Left));
    assert_eq!(selected_edge(&t), Some(edge(1, 2)));
}

#[test]
fn nested_panes_select_the_divider_drawn_next_to_them() {
    // Sidebar 2 · [3 over (10 · 11)].
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Vertical, false, &mut next);
    t.root
        .insert(10, conv(11), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    t.focus(10);
    // ←: the sidebar's divider, in the outer split; →: the inner one.
    assert!(t.select_edge(Dir::Left));
    assert_eq!(selected_edge(&t).map(|e| e.split), Some(1));
    assert!(t.select_edge(Dir::Right));
    let inner = selected_edge(&t).unwrap();
    assert_ne!(inner.split, 1);
    let x11 = exact(&t, 11)[0];
    assert!(t.resize_key("left"));
    assert!(near(exact(&t, 11)[0], x11 - RESIZE_STEP));
    assert!(
        near(exact(&t, 3)[0], exact(&t, 10)[0]),
        "the pane above stays put"
    );
}

#[test]
fn arrows_along_a_divider_go_to_a_junction_which_moves_every_way() {
    // Sidebar 2 · (3 over 10): the sidebar's divider meets the one under 3.
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Vertical, false, &mut next);
    t.next_id = next;
    t.focus(3);
    assert!(t.select_edge(Dir::Left));
    let upright = selected_edge(&t).unwrap();
    // From the middle of 3's side, nothing above; below, the junction.
    assert!(!t.resize_key("up"));
    assert_eq!(selected_edge(&t), Some(upright));
    assert!(!t.resize_key("down"));
    let junction = selected_junction(&t).expect("a junction");
    assert_eq!(junction.len(), 2);
    assert!(junction.contains(&upright));
    // ← moves the upright divider, ↓ the one across.
    let ([x, _, _, h], w2) = (exact(&t, 3), exact(&t, 2)[2]);
    assert!(t.resize_key("left"));
    assert!(near(exact(&t, 2)[2], w2 - RESIZE_STEP) && near(exact(&t, 3)[0], x - RESIZE_STEP));
    assert!(near(exact(&t, 3)[3], h), "← leaves the heights");
    assert!(t.resize_key("down"));
    assert!(near(exact(&t, 3)[3], h + RESIZE_STEP));
    assert!(
        near(exact(&t, 2)[2], w2 - RESIZE_STEP),
        "↓ leaves the widths"
    );
}

#[test]
fn a_junction_level_with_the_panes_middle_is_reached_either_way() {
    // Sidebar 2 · 3 · (10 over 11): 3's right edge meets the divider
    // between 10 and 11 halfway down, the middle of 3's side.
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root
        .insert(3, conv(10), Axis::Horizontal, false, &mut next);
    t.root
        .insert(10, conv(11), Axis::Vertical, false, &mut next);
    t.next_id = next;
    t.focus(3);
    for arrow in ["down", "up"] {
        assert!(t.select_edge(Dir::Right));
        t.resize_key(arrow);
        assert_eq!(selected_junction(&t).map(|j| j.len()), Some(2), "{arrow}");
    }
}

#[test]
fn a_crossing_moves_its_dividers_together() {
    let mut t = cross(3);
    assert!(t.select_edge(Dir::Right));
    assert!(!t.resize_key("down"));
    assert_eq!(
        selected_junction(&t),
        Some(vec![edge(1, 0), edge(2, 0), edge(5, 0)])
    );
    assert!(t.resize_key("right"));
    assert!(near(exact(&t, 10)[0], 0.5 + RESIZE_STEP) && near(exact(&t, 12)[0], 0.5 + RESIZE_STEP));
    assert!(t.resize_key("up"));
    assert!(near(exact(&t, 11)[1], 0.5 - RESIZE_STEP));
    // As far as the tightest divider allows: they stay lined up.
    t.root.set_sizes(5, &[0.6, 0.4]);
    t.root.set_sizes(2, &[0.6, 0.4]);
    t.root.set_sizes(2, &[0.85, 0.15]);
    t.root.set_sizes(5, &[0.85, 0.15]);
    assert!(t.resize_key("shift-right"));
    assert!(near(exact(&t, 10)[2], MIN_SHARE) && near(exact(&t, 12)[2], MIN_SHARE));
    assert!(!t.resize_key("right"), "nothing left to give");
}

#[test]
fn tab_goes_round_the_focused_panes_edges_and_corners() {
    // 3, top left: its right edge, the crossing, its bottom edge.
    let mut t = cross(3);
    assert!(t.select_edge(Dir::Right));
    t.resize_key("tab");
    assert_eq!(
        selected_junction(&t),
        Some(vec![edge(1, 0), edge(2, 0), edge(5, 0)])
    );
    t.resize_key("tab");
    assert_eq!(selected_edge(&t), Some(edge(1, 0)));
    t.resize_key("tab");
    assert_eq!(selected_edge(&t), Some(edge(2, 0)), "round again");
    t.resize_key("shift-tab");
    assert_eq!(selected_edge(&t), Some(edge(1, 0)));
}

#[test]
fn escape_puts_the_sizes_back_and_enter_keeps_them() {
    let mut t = four_columns(10);
    let start = sizes(&t);
    t.select_edge(Dir::Right);
    t.resize_key("left");
    t.resize_key("left");
    assert!(t.resize_key("escape"));
    assert!(!t.resizing());
    assert!(
        sizes(&t)
            .concat()
            .iter()
            .zip(start.concat())
            .all(|(a, b)| near(*a, b))
    );

    t.select_edge(Dir::Right);
    t.resize_key("left");
    let moved = sizes(&t);
    assert!(!t.resize_key("enter"));
    assert!(!t.resizing());
    assert_eq!(sizes(&t), moved);

    // The keyboard going elsewhere keeps them too.
    t.select_edge(Dir::Right);
    t.resize_key("left");
    let moved = sizes(&t);
    t.handle(&UiEvent::InputFocus((RESIZE_INPUT.into(), false)));
    assert!(!t.resizing());
    assert_eq!(sizes(&t), moved);
}

#[test]
fn a_divider_gone_ends_resize_mode() {
    let mut t = four_columns(10);
    t.select_edge(Dir::Right);
    t.close(11);
    let before = sizes(&t);
    assert!(!t.resize_key("left"));
    assert!(!t.resizing());
    assert_eq!(sizes(&t), before);
}

#[test]
fn a_click_on_a_divider_or_where_they_meet_selects_it() {
    let mut t = cross(3);
    // What the host's action carries after `tile-divider:` (`handle` would
    // also give the mode the keyboard, which needs the host).
    assert!(t.select_clicked("tile-2:0"));
    assert_eq!(selected_edge(&t), Some(edge(2, 0)));
    assert!(t.select_clicked("tile-5:0;tile-1:0;tile-2:0"));
    assert_eq!(
        selected_junction(&t),
        Some(vec![edge(1, 0), edge(2, 0), edge(5, 0)])
    );
    // Not ours, or not there: nothing.
    let mut t = cross(3);
    for bad in ["tile-9:0", "tile-2:1", "ws-1:0", ""] {
        assert!(!t.select_clicked(bad), "{bad}");
        assert!(!t.resizing(), "{bad}");
    }
}

#[test]
fn junctions_are_where_dividers_end_on_others() {
    let t = cross(3);
    let js = junctions(&t.root.lines());
    assert_eq!(js.len(), 1);
    assert!(near(js[0].x, 0.5) && near(js[0].y, 0.5));
    // Out of line, they're two T's.
    let mut t = cross(3);
    t.root.set_sizes(5, &[0.3, 0.7]);
    let mut js = junctions(&t.root.lines());
    js.sort_by(|a, b| a.x.total_cmp(&b.x));
    assert_eq!(
        js.iter().map(|j| j.edges.clone()).collect::<Vec<_>>(),
        vec![vec![edge(1, 0), edge(5, 0)], vec![edge(1, 0), edge(2, 0)]]
    );
}
