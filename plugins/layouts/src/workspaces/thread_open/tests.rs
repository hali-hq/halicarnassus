use super::*;
use crate::thread_project;
use OpenOrigin::{General, Navigate};
use hal_sdk::Project;

const LOCAL: &str = "/example/project";
const REMOTE: &str = "remote:example:/project";

fn three() -> Workspaces {
    let mut ws = Workspaces::default();
    ws.insert_new();
    ws.insert_new();
    ws.go(1);
    ws.go(2);
    ws.go(0);
    ws
}

fn put(ws: &mut Workspaces, ix: usize, reference: &str, how: How) -> u32 {
    ws.list[ix].tiling.put(reference, how, None).unwrap()
}

fn place(
    ws: &mut Workspaces,
    thread: &str,
    origin: OpenOrigin,
    default: OpenThreadPlacement,
    parent: impl Fn(&str) -> Option<ThreadParent>,
    project: impl FnOnce(&str) -> Option<String>,
) -> (u32, bool) {
    let reference = format!("thread:{thread}");
    let before = ws.active_id();
    let landed = ws.place_thread(thread, &reference, origin, default, parent, project).unwrap();
    assert!(landed.changed);
    assert!(ws.tiling().is_focused(landed.pane));
    assert_eq!(ws.tiling().command_reference(), reference);
    (landed.pane, ws.active_id() != before)
}

#[test]
fn already_shown_threads_reveal_here_then_by_workspace_recency() {
    for origin in [General, Navigate] {
        let mut ws = three();
        let here = put(&mut ws, 0, "thread:here", How::Replace);
        put(&mut ws, 0, "thread:cover", How::Tab);
        put(&mut ws, 1, "thread:here", How::Replace);
        put(&mut ws, 1, "thread:elsewhere", How::Tab);
        let recent = put(&mut ws, 2, "thread:elsewhere", How::Replace);
        put(&mut ws, 2, "thread:cover", How::Tab);

        for (thread, expected) in [("here", (here, false)), ("elsewhere", (recent, true))] {
            assert_eq!(
                place(
                    &mut ws,
                    thread,
                    origin,
                    OpenThreadPlacement::NewPane,
                    |_| panic!("shown thread should be revealed before ancestry is read"),
                    |_| panic!("shown thread should be revealed before projects are read")
                ),
                expected
            );
        }
        assert_eq!(ws.active, 2);
        assert_eq!(ws.tiling().panes().iter().find(|p| p.id == recent).unwrap().tab_count(), 2);
        let again = ws
            .place_thread(
                "elsewhere",
                "thread:elsewhere",
                origin,
                OpenThreadPlacement::NewPane,
                |_| panic!("shown thread should be revealed before ancestry is read"),
                |_| panic!("shown thread should be revealed before projects are read"),
            )
            .unwrap();
        assert_eq!(again.pane, recent);
        assert!(!again.changed);
        assert_eq!(ws.active, 2);
    }
}

#[test]
fn children_add_tabs_to_current_or_most_recent_ancestor_pane() {
    for origin in [General, Navigate] {
        for (current, hidden) in [(true, false), (true, true), (false, false), (false, true)] {
            let mut ws = three();
            let ancestor = "thread:remote:example:parent";
            put(&mut ws, 1, ancestor, How::Replace);
            put(&mut ws, 2, ancestor, How::Replace);
            let ix = if current { 0 } else { 2 };
            let pane = put(&mut ws, ix, ancestor, How::Replace);
            // Use a picker to cover a hidden ancestor even if its pane looks empty.
            if hidden {
                put(&mut ws, ix, "file:/example/cover", How::Tab);
                let p = &mut ws.list[ix].tiling;
                assert!(p.replace_in_pane_tree(pane, "file:/example/cover", "").is_some());
            }
            // The insertion targets the ancestor's pane, not the target pane.
            let other = put(&mut ws, ix, "thread:other", How::Beside);
            ws.list[ix].tiling.focus_pane_for_test(other);

            let (landed, jumped) = place(
                &mut ws,
                "remote:example:child",
                origin,
                OpenThreadPlacement::Replace,
                |id| {
                    (id == "remote:example:child")
                        .then(|| ThreadParent::Thread("remote:example:parent".into()))
                },
                |_| panic!("open ancestor should take priority over a project"),
            );
            assert_eq!((landed, jumped, ws.active), (pane, !current, ix));
            let tabs = ws.tiling().panes().into_iter().find(|p| p.id == pane).unwrap().tab_shows();
            if hidden {
                assert_eq!(tabs, [ancestor, "", "thread:remote:example:child"]);
            } else {
                assert_eq!(tabs, [ancestor, "thread:remote:example:child"]);
            }
        }
    }
}

#[test]
fn nearest_ancestor_beats_current_workspace_and_grandparent_is_a_fallback() {
    for parent_is_open in [false, true] {
        let mut ws = three();
        let grandparent = put(&mut ws, 0, "thread:grandparent", How::Replace);
        let parent = parent_is_open.then(|| put(&mut ws, 1, "thread:parent", How::Replace));
        let result = place(
            &mut ws,
            "child",
            General,
            OpenThreadPlacement::NewPane,
            |id| match id {
                "child" => Some(ThreadParent::Thread("parent".into())),
                "parent" => Some(ThreadParent::Thread("grandparent".into())),
                _ => panic!("the grandparent is open"),
            },
            |_| panic!("an open ancestor wins over project routing"),
        );
        assert_eq!(result, (parent.unwrap_or(grandparent), parent_is_open));
    }
}

#[test]
fn cycles_and_long_parent_chains_fall_back_to_placement() {
    use std::cell::Cell;
    for cycle in [true, false] {
        let mut ws = three();
        let pane = put(&mut ws, 0, "thread:shown", How::Replace);
        let calls = Cell::new(0);
        let result = place(
            &mut ws,
            "child",
            General,
            OpenThreadPlacement::Replace,
            |id| {
                calls.set(calls.get() + 1);
                assert!(calls.get() <= MAX_ANCESTOR_DEPTH, "ancestor lookup did not stop");
                let parent =
                    if cycle && id != "child" { "child".into() } else { format!("{id}-parent") };
                Some(ThreadParent::Thread(parent))
            },
            |_| None,
        );
        assert_eq!(calls.get(), if cycle { 2 } else { MAX_ANCESTOR_DEPTH });
        assert_eq!(result, (pane, false));
    }
}

#[test]
fn project_routing_uses_owning_project_and_only_explicit_workspace_tags() {
    for (thread, project) in [("worktree-thread", LOCAL), ("remote:example:thread", REMOTE)] {
        for tags in [
            [None, None, None],
            [None, Some(project), None],
            [None, Some(project), Some(project)],
            [Some(project); 3],
        ] {
            let mut ws = three();
            for (workspace, tag) in ws.list.iter_mut().zip(tags) {
                workspace.project = tag.map(str::to_owned);
            }
            // An untagged workspace showing a thread in this project doesn't count.
            put(&mut ws, 2, "thread:project-peer", How::Replace);
            let expected = match tags {
                [Some(_), ..] | [None, None, None] => 0,
                [None, _, Some(_)] => 2,
                _ => 1,
            };
            let (_, jumped) = place(
                &mut ws,
                thread,
                General,
                OpenThreadPlacement::NewPane,
                |_| None,
                |id| {
                    thread_project(
                        id,
                        || {
                            assert_eq!(thread, "worktree-thread");
                            vec![Project {
                                path: LOCAL.into(),
                                name: "Example".into(),
                                threads: vec!["worktree-thread".into(), "project-peer".into()],
                                pinned: vec![],
                                icon: None,
                                icon_picked: false,
                            }]
                        },
                        |remote| {
                            assert_eq!(remote, "remote:example:thread");
                            Some(REMOTE.into())
                        },
                    )
                },
            );
            assert_eq!((ws.active, jumped), (expected, expected != 0));
        }
    }
}

#[test]
fn placement_modes_apply_here_or_after_a_project_jump() {
    use OpenThreadPlacement::*;
    for (mode, remaining, tabs, split) in
        [(NewPane, true, 1, true), (NewTab, true, 2, false), (Replace, false, 1, false)]
    {
        for (expected, origin) in [(0, General), (2, General), (2, Navigate)] {
            let mut ws = three();
            ws.list[expected].project = Some(LOCAL.into());
            let old = put(&mut ws, expected, "thread:old", How::Replace);
            let panes = ws.list[expected].tiling.panes().len();
            let (landed, jumped) =
                place(&mut ws, "new", origin, mode, |_| None, |_| Some(LOCAL.into()));
            assert_eq!((ws.active, jumped), (expected, expected != 0));
            assert_eq!(landed != old, split);
            assert_eq!(ws.tiling().panes().len(), panes + usize::from(split));
            assert_eq!(ws.tiling().shows("thread:old"), remaining);
            assert_eq!(
                ws.tiling().panes().iter().find(|p| p.id == landed).unwrap().tab_count(),
                tabs
            );
        }
    }
}

#[test]
fn navigate_replaces_here_even_with_other_placement_preference() {
    let mut ws = three();
    ws.list[0].project = Some(LOCAL.into());
    ws.list[2].project = Some(LOCAL.into());
    let pane = put(&mut ws, 0, "thread:old", How::Replace);
    assert_eq!(
        place(
            &mut ws,
            "new",
            Navigate,
            OpenThreadPlacement::NewTab,
            |_| None,
            |_| Some(LOCAL.into())
        ),
        (pane, false),
    );
    assert!(!ws.tiling().shows("thread:old"));
    assert_eq!(ws.tiling().panes().iter().find(|p| p.id == pane).unwrap().tab_count(), 1);
}

#[test]
fn empty_picker_is_filled_in_every_placement_mode() {
    use OpenThreadPlacement::*;
    for mode in [NewPane, NewTab, Replace] {
        for workspace in [0, 2] {
            let mut ws = three();
            ws.list[workspace].project = Some(LOCAL.into());
            let tiling = &mut ws.list[workspace].tiling;
            let picker = tiling.open_target().unwrap();
            if workspace == 0 {
                assert_eq!(tiling.replace_in_pane_tree(picker, "thread:", ""), Some(true));
            }
            let count = tiling.panes().len();
            assert_eq!(
                place(&mut ws, "new", General, mode, |_| None, |_| Some(LOCAL.into())),
                (picker, workspace != 0),
            );
            assert_eq!(ws.tiling().panes().len(), count);
            assert_eq!(ws.tiling().panes().iter().find(|p| p.id == picker).unwrap().tab_count(), 1);
        }
    }
}

#[test]
fn every_mode_can_split_beside_fixed_panels() {
    use OpenThreadPlacement::*;
    for mode in [NewPane, NewTab, Replace] {
        let mut ws = Workspaces::default();
        let tiling = ws.tiling_mut();
        let pane = tiling.open_target().unwrap();
        assert_eq!(
            tiling.replace_in_pane_tree(pane, "thread:", "panel:hal.files/files"),
            Some(true),
        );
        assert_eq!(tiling.open_target(), None);
        let (landed, jumped) = place(&mut ws, "new", General, mode, |_| None, |_| None);
        assert!(!jumped);
        assert_ne!(landed, pane);
        assert!(ws.tiling().shows("panel:hal.files/files"));
        assert_eq!(ws.tiling().panes().len(), 3);
    }
}
