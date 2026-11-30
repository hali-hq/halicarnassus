use super::*;

/// Where the ghost would be, as [x0, y0, x1, y1] rounded to hundredths.
fn ghost_rect(t: &Tiling) -> [f32; 4] {
    let c = t.chosen().unwrap();
    let (_, r) = c.tree.rects().into_iter().find(|(p, _)| *p == c.pane).unwrap();
    r.map(|v| (v * 100.).round() / 100.)
}

/// Sidebar (2) · 3 · 10, with a ghost right of 10.
fn two_panes_and_a_ghost() -> Tiling {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    t.ghost = Some(Spot::Beside { target: 10, axis: Axis::Horizontal, before: false });
    t
}

#[test]
fn closing_the_pane_a_ghost_stands_on_gives_the_ghost_up() {
    // ⌘P's ghost beside pane 10, then pane 10 closes.
    let mut t = two_panes_and_a_ghost();
    t.close(10);
    assert_eq!((t.ghost, t.moving, t.stepped), (None, None, None));
    // Pane: Move lifts pane 10, then pane 10 closes.
    let mut t = two_panes_and_a_ghost();
    t.ghost = None;
    t.focus(10);
    assert!(t.lift());
    assert!(t.move_ghost(Dir::Up));
    t.close(10);
    assert_eq!((t.ghost, t.moving, t.stepped), (None, None, None));
}

#[test]
fn the_ghost_moves_without_touching_the_panes() {
    let mut t = two_panes_and_a_ghost();
    let panes = layout(&t);
    let start = ghost_rect(&t);
    for _ in 0..4 {
        assert!(t.move_ghost(Dir::Left));
        assert!(t.move_ghost(Dir::Right));
    }
    assert_eq!(ghost_rect(&t), start);
    // Circles through the edges: up out to the top, down under a pane,
    // right, and back round.
    for _ in 0..4 {
        for dir in [Dir::Up, Dir::Down, Dir::Right, Dir::Left, Dir::Down, Dir::Up, Dir::Right] {
            t.move_ghost(dir);
        }
    }
    assert_eq!(layout(&t), panes);
    assert_eq!(t.pane_count(), 3);
}

#[test]
fn a_ghost_for_a_reference_places_a_pane_showing_it() {
    let mut t = two_panes_and_a_ghost();
    t.ghost_shows = "thread:t7".into();
    let id = t.place_ghost().unwrap();
    assert_eq!(t.root.pane(id).unwrap().show, "thread:t7");
    assert_eq!(t.focused, id);
    // The next ⌘P ghost is an empty pane again.
    assert!(t.ghost_shows.is_empty());
}

#[test]
fn a_ghost_for_a_new_thread_places_an_empty_pane_for_it() {
    // ⌘K's New thread with ⌘Enter: the pane is empty until the thread
    // arrives (Enter then starts it there), and so is its preview.
    let mut t = two_panes_and_a_ghost();
    t.ghost_shows = NEW_THREAD.into();
    assert_eq!(t.chosen().unwrap().tree.pane(t.next_id).unwrap().show, "");
    let id = t.place_ghost().unwrap();
    assert_eq!(t.root.pane(id).unwrap().show, "");
    assert_eq!(t.focused, id);
}

#[test]
fn down_from_beside_a_pane_goes_under_it_then_out_to_the_edge() {
    // Sidebar · 3 · 10, ghost right of 10.
    let mut t = two_panes_and_a_ghost();
    assert!(t.move_ghost(Dir::Down));
    assert_eq!(t.ghost, beside(10, Axis::Vertical, false));
    assert_eq!(ghost_rect(&t), [0.6, 0.5, 1., 1.]);
    assert!(t.move_ghost(Dir::Down));
    assert_eq!(ghost_rect(&t), [0., 0.5, 1., 1.]);
    assert!(!t.move_ghost(Dir::Down));
    // Straight back up: where it came from.
    let edge = t.ghost;
    assert!(t.move_ghost(Dir::Up));
    assert_eq!(t.ghost, beside(10, Axis::Vertical, false));
    // Back up from the edge, not straight after coming down: the
    // bottom half of the pane most in line.
    (t.ghost, t.stepped) = (edge, None);
    assert!(t.move_ghost(Dir::Up));
    assert_eq!(t.ghost, beside(3, Axis::Vertical, false));
    assert!(t.move_ghost(Dir::Up));
    assert_eq!(t.ghost, beside(3, Axis::Vertical, true));
    assert!(t.move_ghost(Dir::Up));
    assert_eq!(ghost_rect(&t), [0., 0., 1., 0.5]);
    assert!(!t.move_ghost(Dir::Up));
}

#[test]
fn left_and_right_step_through_each_panes_halves() {
    let mut t = two_panes_and_a_ghost();
    for spot in [
        beside(10, Axis::Horizontal, true),
        beside(3, Axis::Horizontal, false),
        beside(3, Axis::Horizontal, true),
    ] {
        assert!(t.move_ghost(Dir::Left));
        assert_eq!(t.ghost, spot);
    }
    assert!(t.move_ghost(Dir::Left));
    assert!(t.move_ghost(Dir::Left));
    assert_eq!(t.ghost, beside(2, Axis::Horizontal, true));
    // Out to span the left edge, and no further.
    assert!(t.move_ghost(Dir::Left));
    assert_eq!(ghost_rect(&t), [0., 0., 0.2, 1.]);
    assert!(!t.move_ghost(Dir::Left));
    // Right of the rightmost pane spans the right edge already.
    let mut t = two_panes_and_a_ghost();
    assert!(!t.move_ghost(Dir::Right));
}

#[test]
fn the_ghost_goes_into_a_stack() {
    // Sidebar (2) · 3 · (11 over 12), with a ghost right of 3.
    let mut t = Tiling::default();
    let mut next = 13;
    t.root.insert(3, conv(11), Axis::Horizontal, false, &mut next);
    t.root.insert(11, conv(12), Axis::Vertical, false, &mut next);
    t.next_id = next;
    t.ghost = beside(3, Axis::Horizontal, false);
    // Right: 11 and 12 are as near, so the top one's left half.
    assert!(t.move_ghost(Dir::Right));
    assert_eq!(t.ghost, beside(11, Axis::Horizontal, true));
    assert!(t.move_ghost(Dir::Down));
    assert_eq!(t.ghost, beside(11, Axis::Vertical, false));
    assert!(t.move_ghost(Dir::Right));
    assert_eq!(t.ghost, beside(11, Axis::Horizontal, false));
    // Right again: out to span the right edge.
    assert!(t.move_ghost(Dir::Right));
    let r = ghost_rect(&t);
    assert_eq!((r[1], r[2], r[3]), (0., 1., 1.));
    assert!(!t.move_ghost(Dir::Right));
}

#[test]
fn moving_a_pane_keeps_it_and_its_history() {
    // Sidebar (2) · 3 · 10, moving 3 (with some history) below 10.
    let mut t = two_panes_and_a_ghost();
    t.ghost = None;
    t.root.pane_mut(3).unwrap().show = "thread:t3".into();
    t.root.pane_mut(3).unwrap().navigate("thread:t9");
    t.focus(3);
    let before = layout(&t);
    assert!(t.lift());
    assert_eq!((t.moving, t.ghost), (Some(3), beside(3, Axis::Horizontal, false)));
    // Left skips the sidebar's right half, which would leave 3 where it
    // is; right from there comes back, and right again goes past 10's
    // left half (the same again) to its right.
    assert!(t.move_ghost(Dir::Left));
    assert_eq!(t.ghost, beside(2, Axis::Horizontal, true));
    assert!(t.move_ghost(Dir::Right));
    assert_eq!(t.ghost, beside(3, Axis::Horizontal, false));
    assert!(t.move_ghost(Dir::Right));
    assert_eq!(t.ghost, beside(10, Axis::Horizontal, false));
    assert!(t.move_ghost(Dir::Down));
    assert_eq!(t.ghost, beside(10, Axis::Vertical, false));
    assert_eq!(layout(&t), before);
    assert_eq!(t.place_ghost(), Some(3));
    assert_eq!((t.ghost, t.moving), (None, None));
    // 3's room went to its neighbours, as closing it would; 10 is split with 3 below it.
    assert_eq!(ids(&t), vec![2, 10, 3]);
    let rects = layout(&t);
    let r = |id| rects.iter().find(|(p, _)| *p == id).unwrap().1.map(|v| (v * 100.).round() / 100.);
    assert_eq!(r(2)[2], 0.33);
    assert_eq!(r(10), [0.33, 0., 1., 0.5]);
    assert_eq!(r(3), [0.33, 0.5, 1., 1.]);
    let p = t.root.pane(3).unwrap();
    assert_eq!(
        (p.show.as_str(), p.back.as_slice()),
        ("thread:t9", ["thread:t3".to_owned()].as_slice())
    );
    assert_eq!(t.focused, 3);
}

#[test]
fn moving_a_pane_to_an_edge_and_cancelling() {
    let mut t = two_panes_and_a_ghost();
    t.ghost = None;
    t.focus(10);
    let before = layout(&t);
    assert!(t.lift());
    // Up and out along the top: 10 spans the window above the rest.
    assert!(t.move_ghost(Dir::Up));
    assert!(matches!(t.ghost, Some(Spot::Edge { axis: Axis::Vertical, before: true, .. })));
    // Escape: nothing moved.
    t.ghost = None;
    t.moving = None;
    assert_eq!(layout(&t), before);
    // Again, and Enter this time.
    assert!(t.lift());
    t.ghost = Some(Spot::Edge { axis: Axis::Vertical, before: true, share: 0.5 });
    assert_eq!(t.place_ghost(), Some(10));
    assert_eq!(ids(&t), vec![10, 2, 3]);
    assert_eq!(layout(&t).iter().find(|(p, _)| *p == 10).unwrap().1, [0., 0., 1., 0.5]);
    // Enter beside itself moves nothing.
    let before = layout(&t);
    assert!(t.lift());
    assert_eq!(t.place_ghost(), None);
    assert_eq!(layout(&t), before);
}

#[test]
fn the_sidebar_and_a_lone_pane_dont_move() {
    // From the sidebar, Pane: Move takes the pane commands act on.
    let mut t = two_panes_and_a_ghost();
    t.ghost = None;
    t.focus(10);
    t.focus(2);
    assert!(t.lift());
    assert_eq!(t.moving, Some(10));
    // A lone pane has nowhere to go.
    let mut t = Tiling::default();
    t.close(2);
    assert!(!t.lift());
    assert_eq!((t.ghost, t.moving), (None, None));
}

#[test]
fn enter_places_the_ghost_and_escape_forgets_it() {
    let mut t = two_panes_and_a_ghost();
    let panes = layout(&t);
    t.move_ghost(Dir::Left);
    // Escape: as if it was never there.
    t.ghost = None;
    assert_eq!(layout(&t), panes);
    t.ghost = Some(Spot::Beside { target: 10, axis: Axis::Horizontal, before: true });
    let id = t.place_ghost().unwrap();
    assert_eq!(t.ghost, None);
    assert_eq!(ids(&t), vec![2, 3, id, 10]);
    assert!(t.root.pane(id).unwrap().show.is_empty());
    assert_eq!(t.focused, id);
}

/// Sidebar (2) · 3 · (10 over 11): the user's `AB / AC`.
fn a_column_split_in_two() -> Tiling {
    let mut t = two_panes_and_a_ghost();
    t.ghost = None;
    let mut next = t.next_id;
    t.root.insert(10, conv(11), Axis::Vertical, false, &mut next);
    t.next_id = next;
    t
}

/// The tree's shape and sizes, where each pane is, and what each shows.
type Snapshot = (Vec<Node>, Vec<(u32, [f32; 4])>, Vec<String>);

/// Everything Enter could change: see [`Snapshot`].
fn snapshot(root: &Tile) -> Snapshot {
    let mut shape = Vec::new();
    root.shape(&mut shape);
    let mut ids = Vec::new();
    root.pane_ids(&mut ids);
    let shows = ids.iter().map(|id| root.pane(*id).unwrap().show.clone()).collect();
    (shape, root.rects(), shows)
}

/// Escape, without the host: what `ghost_key` does to the state.
fn escape(t: &mut Tiling) {
    t.ghost = None;
    t.moving = None;
}

/// A fixed walk of arrow keys, `n` long, from `seed`.
fn walk(seed: u32, n: usize) -> Vec<Dir> {
    let mut x = seed;
    (0..n)
        .map(|_| {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            [Dir::Left, Dir::Right, Dir::Up, Dir::Down][(x >> 16) as usize % 4]
        })
        .collect()
}

#[test]
fn moving_shows_the_result_while_choosing() {
    // Move 11 right, out of the stack: the preview already has the four
    // side by side, all full height, and Enter gives exactly that.
    let mut t = a_column_split_in_two();
    t.focus(11);
    let original = snapshot(&t.root);
    assert!(t.lift());
    assert!(t.move_ghost(Dir::Right));
    let chosen = t.chosen().unwrap();
    assert_eq!(chosen.pane, 11);
    let preview = snapshot(&chosen.tree);
    assert!(preview.1.iter().all(|(_, r)| r[1] == 0. && r[3] == 1.), "{:?}", preview.1);
    assert_eq!(preview.1.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [2, 3, 10, 11]);
    // Nothing real changed yet.
    assert_eq!(snapshot(&t.root), original);
    assert_eq!(t.place_ghost(), Some(11));
    assert_eq!(snapshot(&t.root), preview);
}

#[test]
fn escape_after_any_moves_leaves_the_panes_exactly() {
    for seed in 0..40 {
        let mut t = a_column_split_in_two();
        t.focus([3, 10, 11][seed as usize % 3]);
        let original = snapshot(&t.root);
        let next_id = t.next_id;
        if seed % 2 == 0 {
            assert!(t.lift());
        } else {
            t.ghost = Some(Spot::Beside {
                target: t.command_pane(),
                axis: Axis::Horizontal,
                before: false,
            });
        }
        for dir in walk(seed, 30) {
            t.move_ghost(dir);
            assert!(t.chosen().is_some());
            assert_eq!(snapshot(&t.root), original, "seed {seed}");
        }
        escape(&mut t);
        assert!(t.chosen().is_none());
        assert_eq!(snapshot(&t.root), original, "seed {seed}");
        assert_eq!(t.next_id, next_id);
    }
}

#[test]
fn enter_gives_exactly_the_preview() {
    for seed in 0..40 {
        for moving in [true, false] {
            let mut t = a_column_split_in_two();
            t.focus([3, 10, 11][seed as usize % 3]);
            if moving {
                assert!(t.lift());
            } else {
                t.ghost = Some(Spot::Beside {
                    target: t.command_pane(),
                    axis: Axis::Horizontal,
                    before: false,
                });
            }
            for dir in walk(seed + 100, seed as usize % 9) {
                t.move_ghost(dir);
            }
            let chosen = t.chosen().unwrap();
            let (preview, pane, changed) = (snapshot(&chosen.tree), chosen.pane, chosen.changed);
            assert_eq!(t.place_ghost(), changed.then_some(pane), "seed {seed}");
            assert_eq!(snapshot(&t.root), preview, "seed {seed}, moving {moving}");
            assert_eq!(t.next_id, chosen.next_id);
            assert_eq!(t.focused, pane);
        }
    }
}

#[test]
fn moving_there_and_back_doesnt_drift() {
    // Move 11 out to the right and back under 10, over and over: the
    // sizes come back each time.
    let mut t = a_column_split_in_two();
    let original = snapshot(&t.root).1;
    for _ in 0..20 {
        t.focus(11);
        assert!(t.lift());
        t.ghost = Some(Spot::Edge { axis: Axis::Horizontal, before: false, share: 0.3 });
        assert_eq!(t.place_ghost(), Some(11));
        assert!(t.lift());
        t.ghost = beside(10, Axis::Vertical, false);
        assert_eq!(t.place_ghost(), Some(11));
    }
    let now = snapshot(&t.root).1;
    for ((a, ra), (b, rb)) in original.iter().zip(&now) {
        assert_eq!(a, b);
        assert!(ra.iter().zip(rb).all(|(x, y)| (x - y).abs() < 1e-4), "{ra:?} {rb:?}");
    }
}

/// Sidebar (2) · 3 · 10 · 12: three panes side by side.
fn three_side_by_side() -> Tiling {
    let mut t = two_panes_and_a_ghost();
    t.ghost = None;
    let mut next = t.next_id;
    t.root.insert(10, conv(12), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    t
}

#[test]
fn a_moving_pane_comes_back_where_it_started() {
    // The user's report: → then ← in the middle of three.
    let mut t = three_side_by_side();
    t.focus(10);
    let original = snapshot(&t.root);
    assert!(t.lift());
    assert!(t.move_ghost(Dir::Right));
    assert!(t.chosen().unwrap().changed);
    assert!(t.move_ghost(Dir::Left));
    let chosen = t.chosen().unwrap();
    assert!(!chosen.changed);
    assert_eq!(snapshot(&chosen.tree), original);
    // Enter there changes nothing.
    assert_eq!(t.place_ghost(), None);
    assert_eq!(snapshot(&t.root), original);
    assert_eq!((t.ghost, t.moving), (None, None));
}

#[test]
fn every_arrow_and_its_opposite_come_back_to_the_start() {
    let opposite = Dir::opposite;
    // Each layout, its panes, and whether they're all side by side.
    type Case = (fn() -> Tiling, &'static [u32], bool);
    let layouts: [Case; 3] = [
        (
            || {
                let mut t = two_panes_and_a_ghost();
                t.ghost = None;
                t
            },
            &[3, 10],
            true,
        ),
        (a_column_split_in_two, &[3, 10, 11], false),
        (three_side_by_side, &[3, 10, 12], true),
    ];
    for (make, panes, flat) in layouts {
        for &pane in panes {
            for dir in [Dir::Left, Dir::Right, Dir::Up, Dir::Down] {
                let mut t = make();
                t.focus(pane);
                let original = snapshot(&t.root);
                assert!(t.lift());
                if !t.move_ghost(dir) {
                    continue;
                }
                let (away, away_spot) = (t.chosen().unwrap(), t.ghost);
                // Every stop away from the start changes something.
                assert!(
                    away.changed && !t.leaves_it_as_it_was(t.ghost.unwrap()),
                    "pane {pane} {dir:?}"
                );
                assert!(t.move_ghost(opposite(dir)), "pane {pane} {dir:?}");
                let back = t.chosen().unwrap();
                assert!(!back.changed, "pane {pane} {dir:?} then back: {:?}", t.ghost);
                assert_eq!(snapshot(&back.tree), original);
                // Side by side, geometry alone gets back too.
                if flat && matches!(dir, Dir::Left | Dir::Right) {
                    t.ghost = away_spot;
                    t.stepped = None;
                    assert!(t.move_ghost(opposite(dir)));
                    assert!(
                        t.is_home(t.ghost.unwrap()),
                        "pane {pane} {dir:?} by geometry: {:?}",
                        t.ghost
                    );
                }
            }
        }
    }
}
