use super::*;

#[test]
fn archived_threads_close_their_panes_but_not_the_last() {
    // Sidebar (2) · 3 · 10.
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
    assert!(t.close_thread("t10"));
    assert_eq!(ids(&t), vec![2, 3]);
    // 3 is the only pane besides the sidebar: it stays.
    t.root.pane_mut(3).unwrap().show = "thread:t3".into();
    assert!(!t.close_thread("t3"));
    assert_eq!(ids(&t), vec![2, 3]);
}

#[test]
fn drop_moves_and_merges() {
    let mut t = Tiling::default();
    t.root.insert(3, conv(10), Axis::Horizontal, false, &mut t.next_id.clone());
    // Move the sidebar (2) below pane 10.
    assert!(t.drop_pane(2, 10, DropEdge::Bottom));
    assert_eq!(ids(&t), vec![3, 10, 2]);
    // The sidebar takes no tabs.
    assert!(!t.drop_pane(3, 2, DropEdge::Center));
    assert_eq!(ids(&t), vec![3, 10, 2]);
    // Drop pane 10 onto pane 3's center: merges into pane 3 as a tab.
    assert!(t.drop_pane(10, 3, DropEdge::Center));
    assert_eq!(ids(&t), vec![3, 2]);
    assert_eq!(t.root.pane(3).unwrap().tab_shows(), ["thread:", "thread:t10"]);
    assert_eq!(t.root.pane(3).unwrap().current_tab(), 1);
}

#[test]
fn close_reference_keeps_the_last_pane() {
    let mut t = Tiling::default();
    assert!(t.close_reference(SIDEBAR));
    assert_eq!(ids(&t), vec![3]);
    let only = t.root.pane(3).unwrap().show.clone();
    assert!(!t.close_reference(&only));
    assert_eq!(ids(&t), vec![3]);
}

#[test]
fn panes_go_back_and_forward_through_what_they_showed() {
    let mut p = Pane::new(3, "");
    p.navigate("thread:a");
    p.navigate("file:/x");
    p.navigate("thread:b");
    assert!(p.step(false, |_| true));
    assert_eq!(p.show, "file:/x");
    // Gone places are skipped, and forgotten.
    assert!(!p.step(false, |r| r != "thread:a"));
    assert_eq!(p.show, "file:/x");
    assert!(p.step(true, |_| true));
    assert_eq!(p.show, "thread:b");
    assert!(!p.step(true, |_| true));
    // Going somewhere new drops what's ahead.
    p.step(false, |_| true);
    p.navigate("terminal:t1");
    assert!(!p.can_step(true));
    assert_eq!(p.back, vec!["file:/x".to_owned()]);
    // Showing the same thing again isn't a step.
    p.navigate("terminal:t1");
    assert_eq!(p.back.len(), 1);
}

#[test]
fn open_reveals_replaces_or_splits() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    t.focus(10);
    t.focus(3);
    // Already shown: focus it, nothing moves.
    assert!(t.place("thread:t10", Placement::Auto));
    assert_eq!((t.focused, ids(&t).len()), (10, 3));
    // Not shown: replaces the pane used last.
    t.place("file:/a.rs", Placement::Auto);
    assert_eq!(t.root.pane(10).unwrap().show, "file:/a.rs");
    // Never the sidebar, even when it was used last.
    t.focus(2);
    t.place("thread:x", Placement::Replace);
    assert_eq!(t.root.pane(2).unwrap().show, SIDEBAR);
    assert_eq!(t.root.pane(10).unwrap().show, "thread:x");
    // Beside: a new pane next to the one used last.
    t.place("thread:y", Placement::Beside);
    assert_eq!(ids(&t).len(), 4);
    assert_eq!(t.root.pane(t.focused).unwrap().show, "thread:y");
}

#[test]
fn put_lands_where_told_and_leaves_the_focus() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    t.focus(10);
    let (focused, recent) = (t.focused, t.recent.clone());
    // Into a named pane: shown there instead.
    assert_eq!(t.put("thread:a", How::Auto, Some(3)), Ok(3));
    assert_eq!(t.root.pane(3).unwrap().show, "thread:a");
    // A new tab there.
    assert_eq!(t.put("file:/x.rs", How::Tab, Some(3)), Ok(3));
    assert_eq!(t.root.pane(3).unwrap().tab_shows(), ["thread:a", "file:/x.rs"]);
    // A tab that shows it comes to the front rather than another.
    assert_eq!(t.put("thread:a", How::Auto, Some(3)), Ok(3));
    let p = t.root.pane(3).unwrap();
    assert_eq!((p.show.as_str(), p.tab_count()), ("thread:a", 2));
    // Beside: a pane of its own, next to it.
    let id = t.put("thread:b", How::Beside, Some(3)).unwrap();
    assert!(id != 3 && t.root.pane(id).unwrap().show == "thread:b");
    // No pane named: the one `open` would use.
    assert_eq!(t.put("thread:c", How::Replace, None), Ok(10));
    assert_eq!(t.put("thread:c", How::Auto, None), Ok(10));
    // The sidebar shows nothing else; a pane that isn't here.
    assert!(t.put("thread:d", How::Tab, Some(2)).is_err());
    assert!(t.put("thread:d", How::Auto, Some(99)).is_err());
    // None of it moved the focus, or what `open` uses next.
    assert_eq!((t.focused, t.recent.clone()), (focused, recent));
}

#[test]
fn preview_in_tab_reuses_preview_tab_in_pane() {
    let mut t = Tiling::default();
    // Add a Files pane (pane 10) beside pane 3.
    let mut next = t.next_id;
    t.root.insert(3, Pane::new(10, FILES), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    t.focus(10);

    // First click: opens as a new tab in the Files pane.
    assert_eq!(t.preview_in_tab_tree(10, "file:/a.rs", None), Some((10, true)));
    assert_eq!(t.root.pane(10).unwrap().tab_shows(), [FILES, "file:/a.rs"]);
    assert_eq!(t.root.pane(10).unwrap().show, "file:/a.rs");
    assert_eq!(t.focused, 10);

    // Switch back to the Files tab; `a.rs` is now a hidden tab.
    t.root.pane_mut(10).unwrap().switch_tab(0);
    assert_eq!(t.root.pane(10).unwrap().show, FILES);

    // Second click: reuses the hidden preview tab rather than adding another.
    assert_eq!(t.preview_in_tab_tree(10, "file:/b.rs", Some("file:/a.rs")), Some((10, true)));
    assert_eq!(t.root.pane(10).unwrap().tab_shows(), [FILES, "file:/b.rs"]);
    assert_eq!(t.root.pane(10).unwrap().show, "file:/b.rs");
    assert_eq!(t.root.pane(10).unwrap().back, vec!["file:/a.rs".to_owned()]);

    // Clicking an already-open file reveals it without duplicating it.
    t.root.pane_mut(10).unwrap().switch_tab(0);
    assert_eq!(t.preview_in_tab_tree(10, "file:/b.rs", Some("file:/other.rs")), Some((10, true)));
    assert_eq!(t.root.pane(10).unwrap().tab_shows(), [FILES, "file:/b.rs"]);
    assert_eq!(t.root.pane(10).unwrap().show, "file:/b.rs");

    // Closing the preview tab: next click creates a fresh tab in the Files pane.
    t.root.pane_mut(10).unwrap().close_tab(1);
    assert_eq!(t.root.pane(10).unwrap().tab_shows(), [FILES]);
    assert_eq!(t.preview_in_tab_tree(10, "file:/c.rs", Some("file:/b.rs")), Some((10, true)));
    assert_eq!(t.root.pane(10).unwrap().tab_shows(), [FILES, "file:/c.rs"]);
    assert_eq!(t.root.pane(10).unwrap().show, "file:/c.rs");

    // Missing pane returns None so the caller can fall back to `open_in_tab`.
    assert_eq!(t.preview_in_tab_tree(999, "file:/d.rs", None), None);
}

#[test]
fn show_instead_follows_one_pane() {
    let mut t = Tiling::default();
    t.focus(3);
    // Nothing shows the old file: beside.
    assert!(t.show_instead("file:/old.rs", "file:/a.rs"));
    let preview = t.focused;
    assert_eq!(ids(&t).len(), 3);
    // The pane showing the old one takes the new one, even after
    // another pane was used.
    t.focus(3);
    assert!(t.show_instead("file:/a.rs", "file:/b.rs"));
    assert_eq!((t.focused, ids(&t).len()), (preview, 3));
    assert_eq!(t.root.pane(preview).unwrap().show, "file:/b.rs");
    assert_eq!(t.root.pane(preview).unwrap().back, vec!["file:/a.rs".to_owned()]);
    // One shown already is just revealed.
    t.focus(3);
    assert!(t.show_instead("file:/zzz.rs", "file:/b.rs"));
    assert_eq!((t.focused, ids(&t).len()), (preview, 3));
}

#[test]
fn beside_splits_across_the_longer_side() {
    let mut t = Tiling::default();
    // Pane 3 is 80% wide: split right.
    t.focus(3);
    t.place("thread:a", Placement::Beside);
    let a = t.focused;
    assert!(
        matches!(&t.root, Tile::Split { axis: Axis::Horizontal, children, .. } if children.len() == 3)
    );
    // Now 40% wide and full height (0.64 vs 1 at 16:10): split down.
    t.place("thread:b", Placement::Beside);
    let (w, h) = t.root.extent(t.focused).unwrap();
    assert!((w - 0.4).abs() < 1e-5 && (h - 0.5).abs() < 1e-5, "{w} {h}");
    assert_eq!(t.root.extent(a).unwrap().1, 0.5);
}

#[test]
fn a_new_thread_fills_the_pane_waiting_for_it() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, Pane::new(10, ""), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    t.awaiting_thread = Some(10);
    // Even a thread another pane shows goes in the waiting pane.
    t.root.pane_mut(3).unwrap().show = "thread:x".into();
    assert!(t.thread_activated("x"));
    assert_eq!(t.root.pane(10).unwrap().show, "thread:x");
    assert_eq!((t.focused, t.awaiting_thread), (10, None));
}

#[test]
fn a_new_chat_with_no_project_gets_its_pane_when_it_arrives() {
    let mut t = Tiling::default();
    let before = t.pane_ids().len();
    t.split_for_thread = Some(3);
    assert!(t.awaits_thread());
    // Nothing split while its folder is made: a failure leaves no pane.
    assert_eq!(t.pane_ids().len(), before);
    assert!(t.thread_activated_with("chat", |_| true));
    let pane = t.showing("thread:chat").expect("a pane for the chat");
    assert_eq!(t.pane_ids().len(), before + 1);
    assert_eq!((t.focused, t.split_for_thread), (pane, None));
    // A chat already on screen (clicked in the sidebar after a folder that
    // never came) isn't split beside it again, and isn't waited for after.
    t.split_for_thread = Some(3);
    t.awaiting_thread = Some(pane);
    t.thread_activated_with("chat", |_| true);
    assert_eq!(t.pane_ids().len(), before + 1);
    assert_eq!(t.split_for_thread, None);
}

#[test]
fn a_new_thread_replaces_the_focused_panel() {
    let mut t = Tiling::default();
    let tasks = "panel:me.tasks/tasks";
    t.place(tasks, Placement::Auto);
    let panel = t.focused;
    assert_eq!(t.root.pane(panel).unwrap().show, tasks);
    // New thread with the Tasks pane focused: the thread replaces it there.
    assert!(t.fill_focused_panel("thread:x"));
    assert_eq!((t.focused, t.root.pane(panel).unwrap().show.as_str()), (panel, "thread:x"));
    assert_eq!(t.root.pane(3).unwrap().show, "thread:");
    assert!(t.root.pane_mut(panel).unwrap().step(false, |_| true));
    assert_eq!(t.root.pane(panel).unwrap().show, tasks);
    // A thread shown already: left to `open`, which focuses it.
    t.root.pane_mut(3).unwrap().show = "thread:y".into();
    assert!(!t.fill_focused_panel("thread:y"));
    // A conversation pane or the sidebar focused: left to `open`, which
    // never replaces the panel.
    t.focus(3);
    assert!(!t.fill_focused_panel("thread:z"));
    t.focus(panel);
    t.focus(2);
    assert!(!t.fill_focused_panel("thread:z"));
    assert_eq!(t.root.pane(panel).unwrap().show, tasks);
}

#[test]
fn panels_never_replace_content() {
    let mut t = Tiling::default();
    t.focus(3);
    // A panel gets a pane of its own; the conversation stays.
    t.place("panel:hal.files/files", Placement::Auto);
    assert_eq!(ids(&t).len(), 3);
    assert_eq!(t.root.pane(3).unwrap().show, "thread:");
    // Asked for again: it's focused, nothing moves.
    let files = t.focused;
    t.focus(3);
    assert!(t.place("panel:hal.files/files", Placement::Replace));
    assert_eq!((t.focused, ids(&t).len()), (files, 3));
    // The sidebar, once hidden, docks back on the left.
    t.toggle_sidebar();
    assert!(t.showing(SIDEBAR).is_none());
    t.place(SIDEBAR, Placement::Auto);
    assert_eq!(t.root.pane(ids(&t)[0]).unwrap().show, SIDEBAR);
    assert_eq!(t.root.pane(3).unwrap().show, "thread:");
}

#[test]
fn dropped_references_join_or_split() {
    let mut t = Tiling::default();
    // The centre is a tab (`drop_tab`): in a pane with nothing in it yet
    // (a new thread's composer), it's what the pane shows.
    assert!(t.put_dropped(3, "thread:x", None));
    assert_eq!(t.root.pane(3).unwrap().tab_shows(), ["thread:x"]);
    assert!(t.drop_reference("terminal:term-1", 3, DropEdge::Bottom));
    assert_eq!(ids(&t), vec![2, 3, t.focused]);
    assert_eq!(t.root.pane(t.focused).unwrap().show, "terminal:term-1");
    assert!(!t.drop_reference("not a reference", 3, DropEdge::Center));
    assert!(!t.drop_reference("thread:y", 99, DropEdge::Center));
}

#[test]
fn open_with_only_fixed_panels_splits() {
    let mut t = Tiling::default();
    t.root.pane_mut(3).unwrap().show = "panel:hal.files/files".into();
    t.place("thread:x", Placement::Auto);
    assert_eq!(ids(&t).len(), 3);
    assert_eq!(t.root.pane(t.focused).unwrap().show, "thread:x");
}

#[test]
fn a_thread_started_beside_another_goes_in_its_project_not_its_worktree() {
    let project = |path: &str, threads: &[&str]| Project {
        path: path.into(),
        name: String::new(),
        threads: threads.iter().map(|t| (*t).to_owned()).collect(),
        pinned: Vec::new(),
        icon: None,
        icon_picked: false,
    };
    // `wt` works in `/repo/.claude/worktrees/wt`, but it's /repo's thread.
    let projects = [project("/other", &["o1"]), project("/repo", &["main", "wt"])];
    assert_eq!(crate::tiling::open::project_holding(&projects, "wt").as_deref(), Some("/repo"));
    assert_eq!(crate::tiling::open::project_holding(&projects, "o1").as_deref(), Some("/other"));
    assert_eq!(crate::tiling::open::project_holding(&projects, "gone"), None);
}

#[test]
fn cmd_n_shows_the_picker_in_place_and_goes_back() {
    let mut t = Tiling::default();
    t.place("thread:x", Placement::Auto);
    let pane = t.focused;
    assert!(!t.shows_picker());
    // ⌘N: the same pane shows its picker; what it showed is in its history.
    assert!(t.show_picker(pane));
    assert!(t.shows_picker());
    let p = t.root.pane(pane).unwrap();
    assert_eq!(
        (t.focused, p.show.as_str(), p.back.clone()),
        (pane, "", vec!["thread:x".to_owned()])
    );
    // Back again (Escape, ⌘[): the picker isn't a place to come forward to.
    let p = t.root.pane_mut(pane).unwrap();
    assert!(p.step(false, |_| true));
    assert_eq!(p.show, "thread:x");
    assert!(!p.can_step(true));
    assert!(!t.shows_picker());
}

#[test]
fn the_sidebar_is_never_shown_twice() {
    // Sidebar (2) · 3.
    let mut t = Tiling::default();
    let count = |t: &Tiling| {
        ids(t).iter().filter(|id| t.root.pane(**id).unwrap().tab_shows().contains(&SIDEBAR)).count()
    };
    for how in [How::Auto, How::Replace, How::Beside, How::Tab] {
        assert_eq!(t.put(SIDEBAR, how, None), Ok(2));
        assert_eq!(t.put(SIDEBAR, how, Some(3)), Ok(2));
    }
    assert!(t.put_in(3, SIDEBAR));
    t.open_in_tab(SIDEBAR);
    t.drop_tab(3, SIDEBAR, None);
    assert_eq!(ids(&t), vec![2, 3]);
    assert_eq!(count(&t), 1);
    assert_eq!(t.focused, 2);
    // Closed, it can be shown again.
    assert!(t.close_reference(SIDEBAR));
    assert_eq!(count(&t), 0);
    assert!(t.put(SIDEBAR, How::Auto, None).is_ok());
    assert_eq!(count(&t), 1);
}

pub(super) fn local(id: &str, updated_at: u64) -> ThreadSummary {
    ThreadSummary {
        id: id.into(),
        title: None,
        cwd: "/p".into(),
        status: ThreadStatus::Idle,
        updated_at,
        needs_input: false,
        pending_question: false,
        plugin_source: None,
        parent: None,
        background: false,
    }
}

/// Remote panes (and hidden tabs) stay while their computer is offline or
/// hasn't sent its list (a cold restore); only a confirmed removal (or a
/// forgotten computer) repairs them, with a local thread.
#[test]
fn remote_panes_are_repaired_only_once_confirmed_gone() {
    use host::Existence as E;
    const R: &str = "remote:0123456789abcdef:";
    let presence = |id: &str| match id.strip_prefix(R) {
        Some("present") => E::Present,
        Some("offline") => E::Offline,
        Some("pending") => E::PendingSync,
        Some("removed") => E::Removed,
        _ => E::Forgotten,
    };
    let mut t = Tiling::default();
    let mut next = t.next_id;
    for (pane, state) in [(10, "present"), (11, "offline"), (12, "pending"), (13, "removed")] {
        let mut p = Pane::new(pane, format!("thread:{R}{state}"));
        p.add_tab(&format!("thread:{R}removed"));
        p.add_tab(&format!("thread:{R}pending"));
        assert!(p.switch_tab(0));
        t.root.insert(3, p, Axis::Horizontal, false, &mut next);
    }
    t.root.pane_mut(3).unwrap().show = "thread:l1".into();
    let threads = vec![local("l1", 5), local("l2", 9)];
    assert!(t.repair_threads(
        threads.clone(),
        Some(format!("{R}present")),
        presence,
        &mut Vec::new()
    ));
    let shows = |id| t.root.pane(id).unwrap().show.clone();
    assert_eq!(shows(10), format!("thread:{R}present"));
    assert_eq!(shows(11), format!("thread:{R}offline"));
    assert_eq!(shows(12), format!("thread:{R}pending"));
    // Removed: the most recent local thread no pane shows.
    assert_eq!(shows(13), "thread:l2");
    // Hidden tabs: the removed one closed, the pending one kept.
    for id in [10, 11, 12] {
        let tabs = t.root.pane(id).unwrap().tab_shows();
        assert!(!tabs.contains(&format!("thread:{R}removed").as_str()), "{tabs:?}");
        assert!(tabs.contains(&format!("thread:{R}pending").as_str()), "{tabs:?}");
    }
    // Nothing more to do; and before local threads load, nothing at all.
    assert!(!t.repair_threads(threads, None, presence, &mut Vec::new()));
    let mut cold = Tiling::default();
    cold.root.pane_mut(3).unwrap().show = format!("thread:{R}pending");
    assert!(!cold.repair_threads(Vec::new(), None, presence, &mut Vec::new()));
}

#[test]
fn a_forgotten_computers_panels_close_and_a_paired_ones_stay() {
    use host::Existence as E;
    const GONE: &str = "remote:0123456789abcdef:panel:hal.background/main";
    const KEPT: &str = "remote:fedcba9876543210:panel:hal.background/main";
    let presence = |id: &str| if id.starts_with(GONE) { E::Forgotten } else { E::Present };
    let mut t = Tiling::default();
    let mut next = t.next_id;
    let mut p = Pane::new(10, GONE.to_owned());
    p.add_tab(KEPT);
    p.add_tab(&format!("{GONE}#ctx={{\"thread\":\"t\"}}"));
    assert!(p.switch_tab(0));
    t.root.insert(3, p, Axis::Horizontal, false, &mut next);
    t.root.pane_mut(3).unwrap().show = KEPT.into();
    assert!(t.repair_threads(vec![local("l1", 5)], None, presence, &mut Vec::new()));
    // The pane showing it shows its picker; its hidden tab closed.
    let pane = t.root.pane(10).unwrap();
    assert_eq!(pane.show, "");
    assert_eq!(pane.tab_shows().iter().filter(|s| s.starts_with(GONE)).count(), 0);
    assert!(pane.tab_shows().contains(&KEPT));
    assert_eq!(t.root.pane(3).unwrap().show, KEPT);
}

#[test]
fn remote_pane_title_uses_remote_thread_title() {
    const REMOTE_REF: &str = "thread:remote:0123456789abcdef:t1";
    let empty = CatalogIndex::default();
    assert_eq!(
        render::title_of_with(&empty, REMOTE_REF, |id| {
            assert_eq!(id, "remote:0123456789abcdef:t1");
            Some("Deploy API".into())
        }),
        "Deploy API"
    );
    // Falls back to "Conversation" before the remote summary arrives.
    assert_eq!(render::title_of_with(&empty, REMOTE_REF, |_| None), "Conversation");
    // Local thread lookup stays on the catalog.
    assert_eq!(
        render::title_of_with(&empty, "thread:local-uuid", |_| unreachable!()),
        "Conversation"
    );
}

#[test]
fn a_started_draft_shows_its_thread() {
    const R: &str = "remote:0123456789abcdef:";
    let draft = format!("{R}new-1");
    let mut t = Tiling::default();
    let mut next = t.next_id;
    let mut p = Pane::new(10, format!("thread:{draft}"));
    p.add_tab("thread:l1");
    p.add_tab(&format!("thread:{draft}"));
    t.root.insert(3, p, Axis::Horizontal, false, &mut next);
    // Not started yet: it stays.
    assert!(!t.move_started_drafts(|_| None));
    let started = |id: &str| (id == draft).then(|| format!("{R}t9"));
    assert!(t.move_started_drafts(started));
    let pane = t.root.pane(10).unwrap();
    assert_eq!(pane.show, format!("thread:{R}t9"));
    assert!(pane.tab_shows().iter().all(|s| !s.contains("new-1")), "{:?}", pane.tab_shows());
    assert!(!t.move_started_drafts(started));
}

#[test]
fn new_thread_target_precedence_honors_explicit_then_workspace_tag_then_pane_and_workspace_threads()
{
    use crate::tiling::open::NewThreadTarget;

    let project_of = |thread: &str| match thread {
        "a1" => Some("/repo-a".into()),
        "b1" => Some("/repo-b".into()),
        "remote:srv1:r1" => Some("remote:srv1:/srv/a".into()),
        "remote:srv1:r2" => Some("remote:srv1:/srv/b".into()),
        // Unknown or offline remote threads have no cached project.
        _ => None,
    };

    // Sidebar (2) · 3 (thread:b1) · 10 (panel:hal.files/files).
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.pane_mut(3).unwrap().show = "thread:b1".into();
    t.root.insert(3, Pane::new(10, FILES), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    t.project = Some("/repo-a".into());
    t.focus(3);

    // 1. Explicit project argument wins over workspace tag and pane thread.
    assert_eq!(
        t.resolve_new_thread_target(Some("/repo-c"), 3, project_of, |_| false, || unreachable!()),
        NewThreadTarget::Project("/repo-c".into())
    );

    // 2. T-erhi: workspace tag (/repo-a) wins even when the focused pane shows
    //    a foreign thread from /repo-b (for both new_thread_pane and new_thread_in).
    assert_eq!(
        t.resolve_new_thread_target(None, 3, project_of, |_| false, || unreachable!()),
        NewThreadTarget::Project("/repo-a".into())
    );
    // Also when ⌘N (`show_picker`) just replaced pane 3 with its empty picker.
    assert!(t.show_picker(3));
    assert_eq!(
        t.resolve_new_thread_target(None, 3, project_of, |_| false, || unreachable!()),
        NewThreadTarget::Project("/repo-a".into())
    );

    // Tagged remote workspace wins over a foreign local or remote thread.
    t.project = Some("remote:srv1:/srv/a".into());
    t.root.pane_mut(3).unwrap().show = "thread:remote:srv1:r2".into();
    assert_eq!(
        t.resolve_new_thread_target(None, 3, project_of, |_| false, || unreachable!()),
        NewThreadTarget::Project("remote:srv1:/srv/a".into())
    );

    // 3. Untagged workspace: focused pane's thread owning project (local or remote).
    t.project = None;
    t.root.pane_mut(3).unwrap().show = "thread:b1".into();
    assert_eq!(
        t.resolve_new_thread_target(None, 3, project_of, |_| false, || unreachable!()),
        NewThreadTarget::Project("/repo-b".into())
    );
    // ⌘N in an untagged single-thread workspace pushes the thread into `back`:
    // pressing Enter on "New thread" still targets that thread's project.
    assert!(t.show_picker(3));
    assert_eq!(
        t.resolve_new_thread_target(None, 3, project_of, |_| false, || unreachable!()),
        NewThreadTarget::Project("/repo-b".into())
    );

    // Untagged workspace with remote thread preserves qualified remote project id.
    t.root.pane_mut(3).unwrap().show = "thread:remote:srv1:r1".into();
    assert_eq!(
        t.resolve_new_thread_target(None, 3, project_of, |_| false, || unreachable!()),
        NewThreadTarget::Project("remote:srv1:/srv/a".into())
    );

    // 4. Untagged workspace where focused pane is a panel (pane 10) falls back
    //    to the workspace's most recently focused thread pane (pane 3).
    t.focus(10);
    assert_eq!(
        t.resolve_new_thread_target(None, 10, project_of, |_| false, || unreachable!()),
        NewThreadTarget::Project("remote:srv1:/srv/a".into())
    );

    // Offline remote thread whose project isn't cached yet never falls back to
    // an unrelated local project, and avoids duplicate project_of lookups when
    // workspace_thread matches pane_thread.
    t.root.pane_mut(3).unwrap().show = "thread:remote:srv1:offline".into();
    let lookups = std::cell::Cell::new(0);
    assert_eq!(
        t.resolve_new_thread_target(
            None,
            3,
            |thread| {
                lookups.set(lookups.get() + 1);
                project_of(thread)
            },
            |_| false,
            || Some("/repo-a".into()),
        ),
        NewThreadTarget::None
    );
    assert_eq!(lookups.get(), 1);

    // 5. Untagged empty workspace (Here::Nothing): uses sole open project if
    //    unambiguous, otherwise starts a chat with no project instead of
    //    reaching for another workspace's active thread.
    let mut empty = Tiling::default();
    empty.root.pane_mut(3).unwrap().show = String::new();
    assert_eq!(
        empty.resolve_new_thread_target(None, 3, project_of, |_| false, || Some("/only".into())),
        NewThreadTarget::Project("/only".into())
    );
    assert_eq!(
        empty.resolve_new_thread_target(None, 3, project_of, |_| false, || None),
        NewThreadTarget::Projectless
    );
}

#[test]
fn new_thread_beside_a_chat_with_no_project_is_one_too() {
    use crate::tiling::open::NewThreadTarget;

    let project_of = |thread: &str| (thread == "a1").then(|| "/repo-a".to_owned());
    let projectless = |thread: &str| thread == "chat1";
    let mut t = Tiling::default();
    t.root.pane_mut(3).unwrap().show = "thread:chat1".into();
    t.focus(3);
    // Untagged: the chat's own "project" is none, not the sole project.
    assert_eq!(
        t.resolve_new_thread_target(None, 3, project_of, projectless, || Some("/only".into())),
        NewThreadTarget::Projectless
    );
    // ⌘N's picker in its place still knows what it showed.
    assert!(t.show_picker(3));
    assert_eq!(
        t.resolve_new_thread_target(None, 3, project_of, projectless, || unreachable!()),
        NewThreadTarget::Projectless
    );
    // A tagged workspace keeps its project; an explicit one wins too.
    t.project = Some("/repo-a".into());
    assert_eq!(
        t.resolve_new_thread_target(None, 3, project_of, projectless, || unreachable!()),
        NewThreadTarget::Project("/repo-a".into())
    );
    assert_eq!(
        t.resolve_new_thread_target(Some("/repo-c"), 3, project_of, projectless, || {
            unreachable!()
        }),
        NewThreadTarget::Project("/repo-c".into())
    );
}

#[test]
fn new_thread_in_sets_awaiting_thread_for_project_and_projectless_not_none() {
    use crate::tiling::open::NewThreadTarget;

    let mut t = Tiling::default();
    t.root.pane_mut(3).unwrap().show = String::new();

    // Projectless: keeps awaiting_thread = Some(3) so the chat lands in
    // pane 3 once its folder is made.
    let mut started_chat = false;
    t.apply_new_thread_in(
        3,
        NewThreadTarget::Projectless,
        |_| unreachable!(),
        || started_chat = true,
        || unreachable!(),
    );
    assert!(started_chat);
    assert_eq!(t.awaiting_thread, Some(3));
    assert_eq!(t.focused, 3);

    // Project: passes the resolved project and sets awaiting_thread = Some(3).
    t.awaiting_thread = None;
    let mut started_in = None;
    t.apply_new_thread_in(
        3,
        NewThreadTarget::Project("/repo-a".into()),
        |cwd| started_in = Some(cwd.to_owned()),
        || unreachable!(),
        || unreachable!(),
    );
    assert_eq!(started_in.as_deref(), Some("/repo-a"));
    assert_eq!(t.awaiting_thread, Some(3));

    // None (offline remote thread with unknown project): notifies and does not
    // arm awaiting_thread.
    t.awaiting_thread = None;
    let mut notified = false;
    t.apply_new_thread_in(
        3,
        NewThreadTarget::None,
        |_| unreachable!(),
        || unreachable!(),
        || notified = true,
    );
    assert!(notified);
    assert_eq!(t.awaiting_thread, None);
}

#[test]
fn sole_project_only_matches_a_single_usable_project() {
    use crate::tiling::open::sole_project_in;

    let local = |path: &str| Project {
        path: path.into(),
        name: String::new(),
        threads: Vec::new(),
        pinned: Vec::new(),
        icon: None,
        icon_picked: false,
    };

    assert_eq!(sole_project_in(&[], &[]), None);
    assert_eq!(sole_project_in(&[local("/a")], &[]), Some("/a".into()));
    assert_eq!(sole_project_in(&[local("/a"), local("/b")], &[]), None);
    assert_eq!(sole_project_in(&[local("/a")], &["remote:srv1:/r".into()]), None);
    assert_eq!(sole_project_in(&[], &["remote:srv1:/r".into()]), Some("remote:srv1:/r".into()));
    assert_eq!(sole_project_in(&[], &["remote:srv1:/r1".into(), "remote:srv1:/r2".into()]), None);
}

/// A computer's "No project" group isn't a project to start in, so one
/// shared folder there is still the sole project (#576); an offline
/// computer's projects don't count.
#[test]
fn a_computers_no_project_group_isnt_a_usable_project() {
    use crate::tiling::open::sole_project_in;
    use hal_sdk::host::{RemoteProject, RemoteServer, RemoteServerState, RemoteShare};
    let project = |path: &str| RemoteProject {
        id: format!("remote:aaaaaaaaaaaaaaaa:{path}"),
        path: path.into(),
        name: "app".into(),
        threads: vec!["remote:aaaaaaaaaaaaaaaa:t1".into()],
        git: None,
    };
    let server = |id: &str, state| RemoteServer {
        id: id.into(),
        name: "Build server".into(),
        initials: None,
        state,
        synced: true,
    };
    let share = |_: &str| {
        Some(RemoteShare {
            synced: true,
            projects: vec![project("/srv/app"), project(hal_sdk::remote::NO_PROJECT_PATH)],
            threads: Vec::new(),
        })
    };
    let usable = hal_sdk::remote::usable_projects(
        &[server("aaaaaaaaaaaaaaaa", RemoteServerState::Connected)],
        share,
    );
    assert_eq!(usable, ["remote:aaaaaaaaaaaaaaaa:/srv/app"]);
    assert_eq!(sole_project_in(&[], &usable), Some("remote:aaaaaaaaaaaaaaaa:/srv/app".into()));
    let offline = [server("aaaaaaaaaaaaaaaa", RemoteServerState::Offline)];
    assert!(hal_sdk::remote::usable_projects(&offline, share).is_empty());
}

#[test]
fn another_computers_panels_are_told_from_its_threads_and_folders() {
    let r = "remote:0123456789abcdef:";
    assert_eq!(
        hal_sdk::remote::computer_reference(&format!(
            "{r}panel:hal.usage/card#ctx={{\"project\":\"/a:b\"}}"
        )),
        Some(("0123456789abcdef", "panel:hal.usage/card"))
    );
    assert_eq!(
        hal_sdk::remote::computer_reference(&format!("{r}file:/srv/x.rs")),
        Some(("0123456789abcdef", "file:/srv/x.rs"))
    );
    assert_eq!(hal_sdk::remote::computer_reference(&format!("{r}3f2c-uuid")), None);
    assert_eq!(hal_sdk::remote::computer_reference(&format!("{r}/srv/a:b")), None);
    assert_eq!(hal_sdk::remote::computer_reference("panel:hal.usage/card"), None);
}

#[test]
fn every_kind_of_pane_on_another_computer_names_it_and_local_ones_dont() {
    use hal_sdk::remote::pane_server;
    let s = "0123456789abcdef";
    for remote in [
        format!("thread:remote:{s}:3f2c-uuid"),
        format!("thread:remote:{s}:new-1"),
        format!("remote:{s}:panel:hal.usage/card"),
        format!("remote:{s}:file:/srv/a.rs#ctx={{\"project\":\"/srv\"}}"),
        format!("terminal:remote:{s}:term-2"),
    ] {
        assert_eq!(pane_server(&remote), Some(s), "{remote}");
    }
    for local in ["thread:3f2c-uuid", "panel:hal.files/files", "file:/Users/me/a.rs", "", "remote:"]
    {
        assert_eq!(pane_server(local), None, "{local}");
    }
}

#[test]
fn remote_panel_titles_ignore_local_entries_even_when_the_remote_catalog_is_missing() {
    let show = "remote:0123456789abcdef:hal.usage:overview";
    let catalog = [CatalogItem {
        plugin: "hal.usage".into(),
        entry: CatalogEntry {
            reference: "hal.usage:overview".into(),
            title: "Token usage · Allowance".into(),
            ..Default::default()
        },
    }];
    let catalog_index = CatalogIndex::new(&catalog);
    assert_eq!(
        render::title_of_with_panel(&catalog_index, show, |reference| {
            assert_eq!(reference, show);
            Some("Token usage".into())
        }),
        "Token usage"
    );
    assert_eq!(render::title_of_with_panel(&catalog_index, show, |_| None), "Remote pane");
}

/// A workspace about a paired computer's project never falls back to a
/// local thread: a removed or forgotten thread there leaves the picker, even
/// when a local thread is the only candidate.
#[test]
fn a_remote_tagged_workspace_repairs_to_an_empty_picker() {
    use host::Existence as E;
    const R: &str = "remote:0123456789abcdef:";
    let presence = |id: &str| match id.strip_prefix(R) {
        Some("removed") => E::Removed,
        Some("present") => E::Present,
        _ => E::Forgotten,
    };
    let mut t = Tiling { project: Some(format!("{R}/Users/me/app")), ..Tiling::default() };
    let mut next = t.next_id;
    t.root.insert(
        3,
        Pane::new(10, format!("thread:{R}removed")),
        Axis::Horizontal,
        false,
        &mut next,
    );
    t.root.insert(
        10,
        Pane::new(11, "thread:remote:fedcba9876543210:gone"),
        Axis::Horizontal,
        false,
        &mut next,
    );
    t.root.pane_mut(3).unwrap().show = format!("thread:{R}present");
    assert!(t.repair_threads(vec![local("l1", 5)], Some("l1".into()), presence, &mut Vec::new()));
    assert_eq!(t.root.pane(10).unwrap().show, "");
    assert_eq!(t.root.pane(11).unwrap().show, "");
    assert_eq!(t.root.pane(3).unwrap().show, format!("thread:{R}present"));
    // A local tag (or none) keeps repairing with a local thread.
    let mut local_tag = Tiling { project: Some("/Users/me/app".into()), ..Tiling::default() };
    local_tag.root.pane_mut(3).unwrap().show = format!("thread:{R}removed");
    assert!(local_tag.repair_threads(vec![local("l1", 5)], None, presence, &mut Vec::new()));
    assert_eq!(local_tag.root.pane(3).unwrap().show, "thread:l1");
}

#[test]
fn repair_threads_lazy_skips_full_thread_list_when_all_panes_are_valid() {
    let mut t = Tiling::default();
    t.root.pane_mut(3).unwrap().show = "thread:t1".into();
    let mut loaded = 0usize;
    let changed = t.repair_threads_lazy(
        |id| id == "t1",
        || {
            loaded += 1;
            Vec::new()
        },
        Some("t1".into()),
        |_| host::Existence::Present,
        &mut Vec::new(),
    );
    assert!(!changed);
    assert_eq!(loaded, 0);

    // Once the shown thread is gone, `load_threads` runs and replaces the pane.
    let changed = t.repair_threads_lazy(
        |id| id == "t2",
        || {
            loaded += 1;
            vec![local("t2", 10)]
        },
        Some("t2".into()),
        |_| host::Existence::Present,
        &mut Vec::new(),
    );
    assert!(changed);
    assert_eq!(loaded, 1);
    assert_eq!(t.root.pane(3).unwrap().show, "thread:t2");
}

#[test]
fn repair_threads_lazy_drops_gone_hidden_tab_when_shown_tab_is_at_zero() {
    let mut t = Tiling::default();
    {
        let pane = t.root.pane_mut(3).unwrap();
        pane.show = "thread:t1".into();
        pane.at = 0;
        pane.tabs = vec![Tab {
            show: "thread:gone".into(),
            back: Vec::new(),
            forward: Vec::new(),
            name: None,
        }];
    }
    let mut dropped = Vec::new();
    let mut loaded = 0usize;
    let changed = t.repair_threads_lazy(
        |id| id == "t1",
        || {
            loaded += 1;
            vec![local("t1", 10)]
        },
        Some("t1".into()),
        |_| host::Existence::Present,
        &mut dropped,
    );
    assert!(changed);
    assert_eq!(loaded, 1);
    assert!(t.root.pane(3).unwrap().tabs.is_empty());
    assert_eq!(dropped, vec!["thread:gone".to_owned()]);
}
