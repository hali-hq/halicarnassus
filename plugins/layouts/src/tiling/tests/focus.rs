use super::*;

#[test]
fn the_workspace_is_about_the_thread_focused_last() {
    // Sidebar (2) · 3 (empty) · 10 · 11.
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
    t.root.insert(10, conv(11), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    t.root.pane_mut(3).unwrap().show = String::new();
    // Never focused one showing a thread: the first in the tree.
    t.focus(3);
    assert_eq!(t.workspace_thread().as_deref(), Some("t10"));
    t.focus(11);
    assert_eq!(t.workspace_thread().as_deref(), Some("t11"));
    // Going to a panel keeps the thread you were in.
    t.root.pane_mut(10).unwrap().show = "panel:hal.files/files".into();
    t.focus(10);
    assert_eq!(t.workspace_thread().as_deref(), Some("t11"));
    // None shows a thread: nothing.
    t.root.pane_mut(11).unwrap().show = "terminal:term-1".into();
    assert_eq!(t.workspace_thread(), None);
}

#[test]
fn tagged_workspace_picks_most_recent_thread_belonging_to_its_project() {
    // Mixed-project split: Project A worktree (pane 10) + Project B thread (pane 11),
    // with foreign thread B focused. Must publish A's worktree thread, not B.
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.pane_mut(3).unwrap().show = String::new();
    t.root.insert(3, Pane::new(10, "thread:a-wt"), Axis::Horizontal, false, &mut next);
    t.root.insert(10, Pane::new(11, "thread:b1"), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    t.project = Some("/repo-a".into());
    t.focus(10);
    t.focus(11);

    let project_of = |thread: &str| match thread {
        "a-wt" | "a-main" => Some("/repo-a".into()),
        "b1" => Some("/repo-b".into()),
        "remote:srv1:r1" => Some("remote:srv1:/srv/a".into()),
        "remote:srv1:r2" => Some("remote:srv1:/srv/b".into()),
        _ => None,
    };
    assert_eq!(t.workspace_thread_with(project_of).as_deref(), Some("a-wt"));

    // If only a foreign thread is present, no eligible thread exists -> None.
    t.root.pane_mut(10).unwrap().show = "panel:hal.files/files".into();
    assert_eq!(t.workspace_thread_with(project_of), None);

    // Tagged remote workspace: picks matching remote thread even when foreign remote is focused.
    t.project = Some("remote:srv1:/srv/a".into());
    t.root.pane_mut(10).unwrap().show = "thread:remote:srv1:r1".into();
    t.root.pane_mut(11).unwrap().show = "thread:remote:srv1:r2".into();
    t.focus(10);
    t.focus(11);
    assert_eq!(t.workspace_thread_with(project_of).as_deref(), Some("remote:srv1:r1"));
}

#[test]
fn neighbors_by_direction() {
    // Sidebar (2) · 3 · [10 over 11].
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
    t.root.insert(10, conv(11), Axis::Vertical, false, &mut next);
    let rects = t.root.rects();
    assert_eq!(neighbor(&rects, 3, Dir::Right, &[]), Some(10));
    // Both 10 and 11 touch 3: the top one, unless we just came from 11.
    assert_eq!(neighbor(&rects, 3, Dir::Right, &[3, 11, 10]), Some(11));
    assert_eq!(neighbor(&rects, 3, Dir::Right, &[3, 2, 11, 10]), Some(10));
    assert_eq!(neighbor(&rects, 3, Dir::Right, &[11, 10]), Some(11));
    assert_eq!(neighbor(&rects, 11, Dir::Left, &[]), Some(3));
    assert_eq!(neighbor(&rects, 11, Dir::Up, &[]), Some(10));
    assert_eq!(neighbor(&rects, 10, Dir::Down, &[]), Some(11));
    assert_eq!(neighbor(&rects, 10, Dir::Up, &[]), None);
    assert_eq!(neighbor(&rects, 3, Dir::Left, &[]), Some(2));
    assert_eq!(neighbor(&rects, 10, Dir::Right, &[]), None);
}

#[test]
fn ties_go_back_or_to_the_top() {
    // A C D
    // B C D   (A=1, B=2, C=3, D=4)
    let rects = [
        (1, [0.0, 0.0, 0.3, 0.5]),
        (2, [0.0, 0.5, 0.3, 1.0]),
        (3, [0.3, 0.0, 0.6, 1.0]),
        (4, [0.6, 0.0, 1.0, 1.0]),
    ];
    // D, ← C, ←: A, though B was used before.
    assert_eq!(neighbor(&rects, 4, Dir::Left, &[4, 2]), Some(3));
    assert_eq!(neighbor(&rects, 3, Dir::Left, &[3, 4, 2]), Some(1));
    // B, → C, ←: back to B.
    assert_eq!(neighbor(&rects, 3, Dir::Left, &[3, 2, 1]), Some(2));
}

#[test]
fn pane_commands_skip_the_sidebar() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    t.focus(10);
    // A click in the sidebar focuses it, but ⌘D/⌘W keep acting on 10.
    t.focus(2);
    assert_eq!(t.command_pane(), 10);
    t.focus(3);
    assert_eq!(t.command_pane(), 3);
    // Other panels (a terminal, Files) are targets like any pane.
    t.root.pane_mut(10).unwrap().show = "terminal:term-1".into();
    t.focus(10);
    assert_eq!(t.command_pane(), 10);
    t.focus(2);
    assert_eq!(t.command_pane(), 10);
    // Only the sidebar left: the sidebar.
    let mut only = Tiling::default();
    only.root.take(3);
    only.focus(2);
    assert_eq!(only.command_pane(), 2);
}

#[test]
fn clicking_a_header_focuses_its_pane() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, Pane::new(10, "panel:hal.tasks/tasks"), Axis::Vertical, false, &mut next);
    t.next_id = next;
    t.focus(3);
    t.ghost = Some(Spot::Beside { target: 3, axis: Axis::Horizontal, before: false });
    assert!(t.focus_pane(10));
    assert_eq!((t.focused, t.recent.first(), t.ghost.is_none()), (10, Some(&10), true));
    // Again: nothing changes. A pane that's gone isn't focused.
    assert!(!t.focus_pane(10));
    assert!(!t.focus_pane(99));
    assert_eq!(t.focused, 10);
}

#[test]
fn a_picker_taking_the_keyboard_makes_its_pane_the_target() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, Pane::new(10, ""), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    // Split, then focus went back to the old pane (⌘K closing).
    t.focus(10);
    t.focus(3);
    t.ghost = Some(Spot::Beside { target: 3, axis: Axis::Horizontal, before: false });
    assert!(t.handle(&UiEvent::InputFocus((filter_id(10), true))));
    assert_eq!((t.focused, t.recent.first(), t.ghost.is_some()), (10, Some(&10), true));
    // Again, losing it, or another plugin's field: nothing changes.
    assert!(!t.handle(&UiEvent::InputFocus((filter_id(10), true))));
    assert!(!t.handle(&UiEvent::InputFocus((filter_id(3), false))));
    assert!(!t.handle(&UiEvent::InputFocus(("composer:t3".into(), true))));
    assert!(!t.handle(&UiEvent::InputFocus((filter_id(99), true))));
    // A sidebar click opens the thread in the new pane.
    t.place("thread:x", Placement::Auto);
    assert_eq!(t.root.pane(10).unwrap().show, "thread:x");
}

/// A header's nodes, in the wire format (its root last).
fn header_nodes(t: &Tiling, pane: u32, top: bool) -> Vec<hal_sdk::Node> {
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
        panes: 3,
        focused: 3,
        ghost: None,
        widths: Vec::new(),
        glow: None,
        bare: false,
        numbered: Vec::new(),
        workspace: 0,
        dragging: None,
    };
    t.header(t.root.pane(pane).unwrap(), top, false, &cx).into_nodes()
}

/// The header's own click (its root node).
fn header_click(t: &Tiling, pane: u32, top: bool) -> Option<String> {
    let nodes = header_nodes(t, pane, top);
    nodes.last().unwrap().on.iter().find(|h| h.event == EventKind::Click).map(|h| h.action.clone())
}

/// Which of a header's nodes move the pane: its root (the whole header) and
/// how many inside it (the name).
fn header_drags(t: &Tiling, pane: u32, top: bool) -> (bool, usize) {
    let nodes = header_nodes(t, pane, top);
    let payload = format!("pane:{pane}");
    let drags =
        |n: &hal_sdk::Node| n.on.iter().any(|h| h.event == EventKind::Drag && h.action == payload);
    let (root, inside) = nodes.split_last().unwrap();
    (drags(root), inside.iter().filter(|n| drags(n)).count())
}

#[test]
fn a_pane_drags_by_its_whole_header_below_the_title_bar() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, Pane::new(10, "panel:hal.tasks/tasks"), Axis::Vertical, false, &mut next);
    t.root.insert(3, conv(11), Axis::Vertical, false, &mut next);
    // Anywhere on the header, a conversation's too. The name drags on its
    // own as well: its click stops the press before the header sees it.
    assert_eq!(header_drags(&t, 10, false), (true, 1));
    assert_eq!(header_drags(&t, 11, false), (true, 1));
    // Along the window's top the header moves the window: only the name
    // moves the pane.
    assert_eq!(header_drags(&t, 10, true), (false, 1));
    assert_eq!(header_drags(&t, 11, true), (false, 1));
    // The sidebar moves by keys.
    assert_eq!(header_drags(&t, 2, false), (false, 0));
}

#[test]
fn a_header_and_its_title_show_the_arrow_like_a_title_bar() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, Pane::new(10, "panel:hal.tasks/tasks"), Axis::Vertical, false, &mut next);
    t.root.insert(3, conv(11), Axis::Vertical, false, &mut next);
    for (pane, top) in [(10, false), (10, true), (11, false), (11, true)] {
        let nodes = header_nodes(&t, pane, top);
        // The header's own click and the title's: `on_click` gives them the
        // hand; the arrow set after it wins.
        let clicked: Vec<_> = nodes
            .iter()
            .filter(|n| {
                n.on.iter().any(|h| {
                    h.event == EventKind::Click
                        && (h.action.starts_with("tile-focus-pane:")
                            || h.action.starts_with("tile-menu:"))
                })
            })
            .collect();
        assert!(!clicked.is_empty(), "pane {pane}, top {top}");
        for node in clicked {
            let cursor = node.style.iter().rev().find_map(|s| match s {
                Style::Cursor(c) => Some(*c),
                _ => None,
            });
            assert_eq!(cursor, Some(CursorStyle::Arrow), "pane {pane}, top {top}");
        }
    }
}

#[test]
fn headers_of_panes_that_arent_conversations_take_clicks() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, Pane::new(10, "panel:hal.tasks/tasks"), Axis::Vertical, false, &mut next);
    t.root.insert(3, Pane::new(11, ""), Axis::Vertical, false, &mut next);
    assert_eq!(header_click(&t, 10, false).as_deref(), Some("tile-focus-pane:10"));
    assert_eq!(header_click(&t, 11, false).as_deref(), Some("tile-focus-pane:11"));
    // Not along the window's top (focus mode): there the row drags the
    // window, and on Windows a clickable ancestor would stop that.
    assert_eq!(header_click(&t, 10, true), None);
    // A conversation's header view tells the host itself.
    assert_eq!(header_click(&t, 3, false), None);
}

#[test]
fn numbers_go_row_by_row_left_to_right() {
    // Sidebar (2) · A · [B over C] · D: A B D / A C D.
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
    t.root.insert(10, conv(11), Axis::Horizontal, false, &mut next);
    t.root.insert(10, conv(12), Axis::Vertical, false, &mut next);
    t.next_id = next;
    // The sidebar has no number; C starts lower than D, so it comes last.
    assert_eq!(t.numbered(), vec![3, 10, 11, 12]);
}

#[test]
fn numbers_stop_at_ten() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    for id in 10..22 {
        let at = if id == 10 { 3 } else { id - 1 };
        t.root.insert(at, conv(id), Axis::Horizontal, false, &mut next);
    }
    t.next_id = next;
    let numbered = t.numbered();
    assert_eq!(numbered.len(), PANE_NUMBERS);
    assert_eq!(numbered[..3], [3, 10, 11]);
}

#[test]
fn focusing_a_pane_keeps_header_and_body_element_ids_stable() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
    let pane = t.root.pane(10).unwrap();

    let children_ids = |focused: u32| -> Vec<Option<String>> {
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
            panes: 3,
            focused,
            ghost: None,
            widths: Vec::new(),
            glow: None,
            bare: false,
            numbered: Vec::new(),
            workspace: 0,
            dragging: None,
        };
        let nodes = t.pane(pane, false, false, &cx).into_nodes();
        let island = nodes.iter().find(|n| n.id.as_deref() == Some("island-0-10")).unwrap();
        island.children.iter().map(|&ix| nodes[ix as usize].id.clone()).collect()
    };

    // Unfocused: header and body carry explicit ids, not positional None.
    assert_eq!(children_ids(3), vec![Some("header".into()), Some("body".into())]);
    // Focused: the top sheen inserts before them, but their ids don't shift.
    assert_eq!(
        children_ids(10),
        vec![Some("sheen".into()), Some("header".into()), Some("body".into())]
    );

    // Inside a thread pane's header, the mounted conversation header also has
    // an explicit id so the "Finished" badge disappearing on mouse-down can't
    // shift it.
    let header = header_nodes(&t, 10, false);
    assert!(header.iter().any(|n| n.id.as_deref() == Some("header-view")));
}

#[test]
fn empty_pane_mounts_the_picker_view_in_its_pane_slot() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, Pane::new(11, ""), Axis::Horizontal, false, &mut next);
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
        panes: 3,
        focused: 3,
        ghost: None,
        widths: Vec::new(),
        glow: None,
        bare: false,
        numbered: Vec::new(),
        workspace: 0,
        dragging: None,
    };
    let nodes = t.pane(t.root.pane(11).unwrap(), false, false, &cx).into_nodes();
    let body = nodes.iter().find(|n| n.id.as_deref() == Some("body")).unwrap();
    let slot = body.children.iter().find_map(|&ix| match &nodes[ix as usize].kind {
        NodeKind::Slot(spec) => Some(spec),
        _ => None,
    });
    let spec = slot.expect("empty pane mounts a child view");
    assert_eq!(spec.show, Ref::panel(PICKER).as_string());
    assert_eq!(spec.id, "pane-11");
    assert_eq!(spec.props, r#"{"pane":"11"}"#);

    // Inside the mounted picker view, clicking blank background keeps the
    // arrow cursor and stops propagation so the filter input isn't blurred.
    let picker_cx = Ctx {
        catalog: &render::EMPTY_CATALOG,
        recent: OnceCell::from(Vec::new()),
        active: OnceCell::from(None),
        threads: OnceCell::from(Vec::new()),
        shared_activity: None,
        activity: OnceCell::from(HashMap::new()),
        projects: OnceCell::from(Vec::new()),
        now: OnceCell::from(0),
        computers: OnceCell::from(hal_sdk::remote::Computers::default()),
        computer_titles: OnceCell::new(),
        own: None,
        incoming_reference: None,
        open: Vec::new(),
        panes: 0,
        focused: 11,
        ghost: None,
        widths: Vec::new(),
        glow: None,
        bare: false,
        numbered: Vec::new(),
        workspace: 0,
        dragging: None,
    };
    let picker_nodes = t.empty_pane(t.root.pane(11).unwrap(), &picker_cx).into_nodes();
    let root = picker_nodes.last().unwrap();
    let click = root.on.iter().find(|h| h.event == EventKind::Click).map(|h| h.action.as_str());
    assert_eq!(click, Some("tile-focus-pane:11"));
    let cursor = root.style.iter().rev().find_map(|s| match s {
        Style::Cursor(c) => Some(*c),
        _ => None,
    });
    assert_eq!(cursor, Some(CursorStyle::Arrow));
}

#[test]
fn tab_strip_empty_space_focuses_its_pane_with_the_arrow_cursor() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    let mut p = Pane::new(10, "panel:hal.tasks/tasks");
    p.add_tab("panel:hal.files/files");
    t.root.insert(3, p, Axis::Horizontal, false, &mut next);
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
        panes: 3,
        focused: 3,
        ghost: None,
        widths: Vec::new(),
        glow: None,
        bare: false,
        numbered: Vec::new(),
        workspace: 0,
        dragging: None,
    };
    let click_and_cursor = |top: bool| {
        let nodes = t.tab_strip(t.root.pane(10).unwrap(), top, false, 0., &cx).into_nodes();
        let root = nodes.last().unwrap();
        assert_eq!(root.id.as_deref(), Some("tabs"));
        let click = root.on.iter().find(|h| h.event == EventKind::Click).map(|h| h.action.clone());
        let cursor = root.style.iter().rev().find_map(|s| match s {
            Style::Cursor(c) => Some(*c),
            _ => None,
        });
        (click, cursor)
    };
    assert_eq!(
        click_and_cursor(false),
        (Some("tile-focus-pane:10".to_owned()), Some(CursorStyle::Arrow))
    );
    // Along the window's top (focus mode) the strip drags the window, and on
    // Windows a clickable ancestor would stop that.
    assert_eq!(click_and_cursor(true), (None, Some(CursorStyle::Arrow)));
}
