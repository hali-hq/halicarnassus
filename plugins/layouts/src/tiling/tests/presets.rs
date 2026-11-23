use super::*;

#[test]
fn presets_arrange_the_conversation_and_keep_the_sidebar() {
    let threads = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
    // Sidebar · thread:c · a terminal, focus on c.
    let mut t = Tiling::default();
    t.root.pane_mut(3).unwrap().show = "thread:c".into();
    t.root.pane_mut(3).unwrap().back.push("thread:old".into());
    let mut next = t.next_id;
    t.root.insert(3, Pane::new(10, "terminal:7"), Axis::Vertical, false, &mut next);
    t.next_id = next;
    t.focus(3);

    t.arrange(Preset::One, Some("a"), &threads);
    assert_eq!(shows(&t), vec![SIDEBAR, "thread:c"]);
    // The conversation's pane is kept, history and all, and focused.
    assert_eq!(t.focused, 3);
    assert_eq!(t.root.pane(3).unwrap().back, vec!["thread:old".to_owned()]);
    assert!(near(t.root.extent(2).unwrap().0, 0.2));

    t.arrange(Preset::SideBySide, Some("a"), &threads);
    // The second: the active thread, since no other pane shows one.
    assert_eq!(shows(&t), vec![SIDEBAR, "thread:c", "thread:a"]);
    assert_eq!(arrangement_of(&t), Arrangement::Split(Axis::Horizontal, vec![
        Arrangement::Pane(2), Arrangement::Pane(3), Arrangement::Pane(ids(&t)[2]),
    ]));
    assert!(near(t.root.extent(3).unwrap().0, 0.4));

    t.arrange(Preset::TerminalBelow, Some("a"), &threads);
    assert_eq!(shows(&t), vec![SIDEBAR, "thread:c", TERMINAL]);
    // The new terminal it asks for goes below, not in place of the conversation.
    t.place("terminal:9", Placement::Beside);
    assert_eq!(shows(&t), vec![SIDEBAR, "thread:c", "terminal:9"]);
    assert_eq!(t.focused, 3);
    let Arrangement::Split(Axis::Horizontal, kids) = arrangement_of(&t) else { panic!() };
    assert!(matches!(&kids[1], Arrangement::Split(Axis::Vertical, _)));

    t.arrange(Preset::FilesBeside, None, &threads);
    assert_eq!(shows(&t), vec![SIDEBAR, "thread:c", FILES]);
    assert_eq!(t.focused, 3);
}

#[test]
fn presets_reuse_a_shown_terminal_and_work_without_the_sidebar() {
    let mut t = Tiling::default();
    t.toggle_sidebar();
    assert_eq!(ids(&t), vec![3]);
    let mut next = t.next_id;
    t.root.insert(3, Pane::new(10, "terminal:7"), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    t.arrange(Preset::TerminalBelow, None, &[]);
    // No thread anywhere: the pane stands for the active one.
    assert_eq!(shows(&t), vec!["thread:", "terminal:7"]);
    assert_eq!(ids(&t), vec![3, 10]);
    // Nothing for a second conversation: an empty pane, picking.
    t.arrange(Preset::SideBySide, None, &[]);
    assert_eq!(shows(&t), vec!["thread:", ""]);
    // The tabbed panel, shown already, is kept as it is: no new terminal.
    let mut next = t.next_id;
    let last = ids(&t)[1];
    t.root.insert(last, Pane::new(next + 10, TERMINAL), Axis::Horizontal, false, &mut next);
    t.next_id = next + 11;
    t.arrange(Preset::TerminalBelow, None, &[]);
    assert_eq!(shows(&t), vec!["thread:", TERMINAL]);
    assert_eq!(t.awaiting_terminal, None);
}

#[test]
fn presets_take_the_second_conversation_from_another_pane() {
    let mut t = Tiling::default();
    t.root.pane_mut(3).unwrap().show = "thread:x".into();
    let mut next = t.next_id;
    t.root.insert(3, Pane::new(10, "thread:y"), Axis::Vertical, false, &mut next);
    t.next_id = next;
    t.focus(10);
    t.arrange(Preset::SideBySide, Some("z"), &["z".into()]);
    assert_eq!(shows(&t), vec![SIDEBAR, "thread:y", "thread:x"]);
    assert_eq!(ids(&t), vec![2, 10, 3]);
}
