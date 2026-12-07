//! A thread's removal releases the terminals its tabs' history kept, which
//! stay in the published kept list until hal.terminal has parked them
//! (`workspaces::released`).

use super::*;
use crate::membership::{self, Membership};
use crate::workspaces::Workspaces;

const T1: &str = "terminal:t1";
const T2: &str = "terminal:t2";

#[test]
fn an_archived_tabs_history_stays_kept_until_its_terminals_are_parked() {
    // Pane 1: the thread, with a terminal in its Back. Pane 2: a file.
    let mut ws =
        Workspaces::from_tiling(Tiling::of_panes(&[&[&["thread:x", T1]], &[&["file:/a"]]]));
    let held = ws.held_terminals();
    assert_eq!(held, [T1]);
    assert!(ws.list[0].tiling.close_thread("x"));
    ws.release_dropped(&held);
    assert!(ws.tiling().kept_references().is_empty(), "the pane and its Back are gone");
    assert_eq!(ws.released(), [T1]);
    assert_eq!(ws.published_kept(), [T1], "still kept, for hal.terminal to park");

    // park-released failed, was refused or its answer was lost: nothing
    // answers, and it stays, across a save and a load too.
    let mut ws = Workspaces::from_json(&ws.to_json()).unwrap();
    assert_eq!(ws.published_kept(), [T1]);

    // A terminal opened (then moved on from) while the answer is pending
    // is published at once, with what waits.
    let pane = ids(ws.tiling())[0];
    let p = ws.tiling_mut().root.pane_mut(pane).unwrap();
    p.navigate(T2);
    p.navigate("file:/b");
    assert_eq!(ws.published_kept(), ["file:/a", T1, T2]);

    // Only hal.terminal's answer lets go of it, and only of what it names.
    assert!(!ws.parked_released(&["terminal:other".into()]));
    assert!(ws.parked_released(&[T1.into()]));
    assert_eq!(ws.published_kept(), ["file:/a", T2]);
    assert!(!ws.to_json().to_string().contains("released"), "nothing left to save");
}

#[test]
fn an_offscreen_blank_keeps_the_panes_history() {
    let mut ws = Workspaces::from_tiling(Tiling::default());
    ws.list.push(crate::workspaces::Workspace::new(1, Tiling::of_panes(&[&[&["thread:x", T1]]])));
    let held = ws.held_terminals();
    assert!(ws.blank_offscreen("x"));
    ws.release_dropped(&held);
    // Blanking only clears what the pane shows: its Back stays, so nothing
    // needs parking, and it's still kept.
    assert!(ws.released().is_empty());
    assert_eq!(ws.published_kept(), [T1]);
}

#[test]
fn a_render_prune_of_a_gone_threads_hidden_tab_releases_its_history() {
    let mut ws =
        Workspaces::from_tiling(Tiling::of_panes(&[&[&["thread:l1"], &["thread:gone", T1]]]));
    let pane = ids(ws.tiling())[0];
    assert!(ws.tiling_mut().root.pane_mut(pane).unwrap().switch_tab(0));
    let threads = vec![super::open::local("l1", 5)];
    let mut dropped = Vec::new();
    let present = |_: &str| host::Existence::Present;
    assert!(ws.tiling_mut().repair_threads(threads, None, present, &mut dropped));
    assert_eq!(dropped, ["thread:gone", T1], "what the closed tab held");
    ws.release(&dropped);
    assert!(ws.tiling().kept_references().is_empty(), "the hidden tab went");
    assert_eq!(ws.released(), [T1]);
    assert_eq!(ws.published_kept(), [T1]);
}

#[test]
fn a_released_terminal_is_still_the_layouts_for_membership() {
    let mut ws =
        Workspaces::from_tiling(Tiling::of_panes(&[&[&["thread:x", T1]], &[&["file:/a"]]]));
    let held = ws.held_terminals();
    ws.list[0].tiling.close_thread("x");
    ws.release_dropped(&held);
    assert_eq!(membership::has_terminals(&ws, &[("", "t1")]), [Membership::Yes]);
    ws.parked_released(&[T1.into()]);
    assert_eq!(membership::has_terminals(&ws, &[("", "t1")]), [Membership::No]);
}

#[test]
fn nothing_dropped_releases_nothing() {
    let mut ws =
        Workspaces::from_tiling(Tiling::of_panes(&[&[&["thread:x", T1]], &[&["thread:y"]]]));
    let held = ws.held_terminals();
    assert!(ws.list[0].tiling.close_thread("y"));
    ws.release_dropped(&held);
    assert!(ws.released().is_empty());
}

/// Astra's round 7: archiving the active thread in the last content pane
/// leaves the pane, and the host's pick of the next thread navigates it,
/// clearing Forward. That navigation is part of the archive: what it drops
/// is released. A user's own activation afterwards keeps stage 1's rule.
#[test]
fn an_archived_active_threads_replacement_releases_what_it_drops() {
    let forward_to = |l: &mut crate::Layouts, terminal: &str| {
        let p = l.ws.tiling_mut().root.pane_mut(3).unwrap();
        p.navigate(terminal);
        assert!(p.step(false, |_| true));
        assert_eq!(p.forward, [terminal]);
    };
    let mut l = crate::Layouts::default();
    // The sidebar and one content pane, showing the active thread with a
    // terminal only in its Forward.
    let mut t = Tiling::default();
    t.root.pane_mut(3).unwrap().show = "thread:a".into();
    l.ws = Workspaces::from_tiling(t);
    forward_to(&mut l, T1);
    l.active = Some("a".into());
    // The archive itself leaves the last pane as it is.
    assert!(!l.thread_deleted("a"));
    assert!(l.ws.released().is_empty());
    // An unrelated archive before the replacement arrives (a new chat's
    // folder is made first) doesn't forget the pending one.
    assert!(!l.thread_deleted("unrelated"));
    // The host's pick of the next thread.
    assert!(l.active_thread_changed("b"));
    assert!(!l.ws.tiling().kept_references().contains(&T1.to_owned()), "Forward cleared");
    assert_eq!(l.ws.released(), [T1]);
    assert!(l.ws.published_kept().contains(&T1.to_owned()));
    // Later, the user's own: what it drops isn't released.
    forward_to(&mut l, T2);
    assert!(l.active_thread_changed("c"));
    assert!(!l.ws.published_kept().contains(&T2.to_owned()));
    assert_eq!(l.ws.released(), [T1]);
}

/// A released terminal the layout holds again is the layout's once more:
/// its own membership takes over, and the user's later close is theirs.
#[test]
fn a_released_terminal_held_again_is_the_layouts_again() {
    let mut ws =
        Workspaces::from_tiling(Tiling::of_panes(&[&[&["thread:x", T1]], &[&["file:/a"]]]));
    let held = ws.held_terminals();
    ws.list[0].tiling.close_thread("x");
    ws.release_dropped(&held);
    assert_eq!(ws.released(), [T1]);
    let pane = ids(ws.tiling())[0];
    ws.tiling_mut().root.pane_mut(pane).unwrap().navigate(T1);
    ws.supersede_held();
    assert!(ws.released().is_empty());
}
