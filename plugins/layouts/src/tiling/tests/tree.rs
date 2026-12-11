use super::*;

#[test]
fn split_same_axis_adds_a_sibling() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    assert!(t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next));
    let Tile::Split { sizes, children, .. } = &t.root else { panic!() };
    assert_eq!(children.len(), 3);
    assert!((sizes[1] - 0.4).abs() < 1e-5 && (sizes[2] - 0.4).abs() < 1e-5);
    assert_eq!(ids(&t), vec![2, 3, 10]);
}

#[test]
fn split_other_axis_nests() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    assert!(t.root.insert(3, conv(10), Axis::Vertical, true, &mut next));
    let Tile::Split { children, .. } = &t.root else { panic!() };
    assert!(
        matches!(&children[1], Tile::Split { axis: Axis::Vertical, children, .. } if children.len() == 2)
    );
    assert_eq!(ids(&t), vec![2, 10, 3]);
}

#[test]
fn take_collapses_and_flattens() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Vertical, false, &mut next);
    // Removing 10 leaves a one-child vertical split, which collapses back
    // into the horizontal root.
    assert!(t.root.take(10).is_some());
    let Tile::Split { children, sizes, .. } = &t.root else { panic!() };
    assert_eq!(children.len(), 2);
    assert!(children.iter().all(|c| matches!(c, Tile::Pane(_))));
    assert!((sizes.iter().sum::<f32>() - 1.).abs() < 1e-5);
    // The last pane can't be removed.
    assert!(t.root.take(2).is_some());
    assert!(matches!(t.root, Tile::Pane(Pane { id: 3, .. })));
    assert!(t.root.take(3).is_none());
}

/// Pane `id`'s place as [x0, y0, x1, y1], rounded to hundredths.
fn rect(t: &Tiling, id: u32) -> [f32; 4] {
    let (_, r) = t.root.rects().into_iter().find(|(p, _)| *p == id).unwrap();
    r.map(|v| (v * 100.).round() / 100.)
}

#[test]
fn narrow_panes_are_cramped() {
    let cx = Ctx {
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
        panes: 2,
        focused: 3,
        ghost: None,
        widths: vec![(2, 200.), (3, 900.)],
        glow: None,
        bare: false,
        numbered: Vec::new(),
        workspace: 0,
        dragging: None,
    };
    assert!(cx.cramped(2));
    assert!(!cx.cramped(3));
    assert!(!cx.sliver(2));
    // Unknown width (before the first layout): not cramped.
    assert!(!cx.cramped(7));
}

#[test]
fn rects_follow_the_sizes() {
    let t = Tiling::default();
    assert_eq!(rect(&t, 2), [0., 0., 0.2, 1.]);
    assert_eq!(rect(&t, 3), [0.2, 0., 1., 1.]);
}
