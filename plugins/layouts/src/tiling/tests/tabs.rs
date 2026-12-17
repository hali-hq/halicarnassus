use super::*;

#[test]
fn tabs_open_switch_and_keep_their_history() {
    let mut p = Pane::new(3, "a");
    p.navigate("a2");
    p.add_tab("b");
    assert_eq!(p.tab_shows(), ["a2", "b"]);
    assert_eq!(p.current_tab(), 1);
    // A new tab goes right after the shown one.
    p.switch_tab(0);
    p.add_tab("c");
    assert_eq!(p.tab_shows(), ["a2", "c", "b"]);
    // Each tab keeps its own back/forward.
    p.switch_tab(0);
    assert_eq!(p.show, "a2");
    assert!(p.step(false, |_| true));
    assert_eq!(p.show, "a");
    p.switch_tab(2);
    assert!(!p.can_step(false));
    p.switch_tab(0);
    assert!(p.can_step(true));
}

#[test]
fn closing_a_tab_shows_the_next_else_the_one_before() {
    let mut p = tabbed(&["a", "b", "c"], 1);
    assert!(p.close_tab(1));
    assert_eq!((p.tab_shows(), p.show.as_str()), (vec!["a", "c"], "c"));
    assert!(p.close_tab(1));
    assert_eq!((p.tab_shows(), p.show.as_str()), (vec!["a"], "a"));
    assert!(!p.close_tab(0), "the last tab stays");
    // Closing one before the shown one keeps showing it.
    let mut p = tabbed(&["a", "b", "c"], 2);
    assert!(p.close_tab(0));
    assert_eq!((p.tab_shows(), p.current_tab()), (vec!["b", "c"], 1));
}

#[test]
fn moving_tabs_keeps_the_shown_one() {
    for from in 0..4 {
        for to in 0..4 {
            for at in 0..4 {
                let mut p = tabbed(&["a", "b", "c", "d"], at);
                let shown = p.show.clone();
                p.move_tab(from, to);
                let mut want = vec!["a", "b", "c", "d"];
                let tab = want.remove(from);
                want.insert(to, tab);
                assert_eq!(p.tab_shows(), want, "{from}→{to} showing {at}");
                assert_eq!(p.show, shown);
                assert_eq!(p.tab_shows()[p.current_tab()], shown);
            }
        }
    }
}

#[test]
fn dropping_a_tab_on_another_lands_beside_it() {
    // a b c d, dragging a: onto c's right half → b c a d.
    let mut p = tabbed(&["a", "b", "c", "d"], 0);
    p.move_tab(0, drop_place(0, 2, DropEdge::Right));
    assert_eq!(p.tab_shows(), ["b", "c", "a", "d"]);
    // d onto b's left half → a d b c.
    let mut p = tabbed(&["a", "b", "c", "d"], 0);
    p.move_tab(3, drop_place(3, 1, DropEdge::Left));
    assert_eq!(p.tab_shows(), ["a", "d", "b", "c"]);
}

#[test]
fn hidden_tabs_can_go_without_touching_the_shown_one() {
    let mut p = tabbed(&["x", "a", "x", "b"], 3);
    assert!(p.retain_hidden_tabs(|s| s != "x"));
    assert_eq!((p.tab_shows(), p.show.as_str()), (vec!["a", "b"], "b"));
}

#[test]
fn closing_a_reference_closes_its_tabs_first() {
    let mut t = Tiling::default();
    *t.root.pane_mut(3).unwrap() = {
        let mut p = tabbed(&["thread:a", "terminal:c"], 0);
        p.id = 3;
        p
    };
    // Only the sidebar and this pane: its tab goes, the pane stays.
    assert!(t.close_reference("terminal:c"));
    assert_eq!(t.root.pane(3).unwrap().tab_shows(), ["thread:a"]);
    // The shown tab goes too, quietly (no host calls), and the next one shows.
    *t.root.pane_mut(3).unwrap() = {
        let mut p = tabbed(&["thread:a", "terminal:c", "file:/d"], 1);
        p.id = 3;
        p
    };
    assert!(t.close_reference("terminal:c"));
    let p = t.root.pane(3).unwrap();
    assert_eq!((p.tab_shows(), p.show.as_str()), (vec!["thread:a", "file:/d"], "file:/d"));
    // A pane's last tab isn't closed by it (the pane is, when it isn't the last).
    assert!(!t.close_reference("thread:x"));
}

#[test]
fn names_stay_with_their_tabs_and_what_they_named() {
    let mut p = tabbed(&["a", "b", "c"], 1);
    assert!(p.rename_tab(0, "  First "));
    assert!(p.rename_tab(1, "Second"));
    assert!(!p.rename_tab(1, "Second"), "no change");
    assert!(!p.rename_tab(3, "Nowhere"));
    assert_eq!(p.tab_names(), [Some("First"), Some("Second"), None]);
    // Switching and moving keep each name on its tab.
    p.switch_tab(0);
    p.move_tab(0, 2);
    assert_eq!(p.tab_shows(), ["b", "c", "a"]);
    assert_eq!(p.tab_names(), [Some("Second"), None, Some("First")]);
    // Showing something else, the tab says what that is; back, it's named again.
    p.navigate("a2");
    assert_eq!(p.tab_names(), [Some("Second"), None, None]);
    assert!(p.step(false, |_| true));
    assert_eq!(p.tab_names(), [Some("Second"), None, Some("First")]);
    // Closing the shown tab brings the next one's name forward.
    p.switch_tab(0);
    p.close_tab(0);
    assert_eq!((p.show.as_str(), p.shown_name()), ("c", None));
    p.switch_tab(1);
    assert_eq!((p.show.as_str(), p.shown_name()), ("a", Some("First")));
    // An empty name takes it away.
    assert!(p.rename_tab(1, " "));
    assert_eq!(p.tab_names(), [None, None]);
}

#[test]
fn named_tabs_round_trip_and_reopen_with_their_names() {
    let mut t = Tiling::default();
    let mut p = tabbed(&["thread:a", "file:/b"], 0);
    p.id = 3;
    p.rename_tab(0, "Shown");
    p.rename_tab(1, "Behind");
    *t.root.pane_mut(3).unwrap() = p;
    let back = Tiling::from_json(&Value::parse(&t.to_json().to_string()).unwrap()).unwrap();
    assert_eq!(back.root.pane(3).unwrap().tab_names(), [Some("Shown"), Some("Behind")]);
    // ⌘W then ⌘Z: the tab comes back named.
    assert!(t.close_tab_undoably(3, 1));
    assert_eq!(t.reopen(), Some(3));
    assert_eq!(t.root.pane(3).unwrap().tab_names(), [Some("Shown"), Some("Behind")]);
}

#[test]
fn a_tab_menu_follows_its_tab_and_renames_it() {
    let mut t = Tiling::default();
    *t.root.pane_mut(3).unwrap() = {
        let mut p = tabbed(&["a", "b", "c"], 0);
        p.id = 3;
        p
    };
    t.tab_menu = Some(TabMenu { pane: 3, ix: 1, show: "b".into(), picked: None });
    assert_eq!(t.tab_menu_target(), Some((3, 1)));
    // Its tab moved while the menu was open: the menu goes with it.
    t.root.pane_mut(3).unwrap().move_tab(1, 2);
    assert_eq!(t.tab_menu_target(), Some((3, 2)));
    let input = tab_name_input(3);
    assert_eq!(t.tab_menu_input(&input, "Bee", None), Some(true));
    assert_eq!(t.root.pane(3).unwrap().tab_names(), [None, None, Some("Bee")]);
    assert_eq!(t.tab_menu_input("tab-name-4", "x", None), None, "another field");
    // Down picks Close tab; Enter closes the tab.
    assert_eq!(t.tab_menu_input(&input, "Bee", Some("down")), Some(false));
    assert_eq!(t.tab_menu.as_ref().and_then(|m| m.picked), Some(0));
    assert_eq!(t.tab_menu_input(&input, "Bee", Some("enter")), Some(true));
    assert_eq!(t.root.pane(3).unwrap().tab_shows(), ["a", "c"]);
    assert!(t.tab_menu.is_none());
    // Its tab gone, the menu has nothing to rename.
    t.tab_menu = Some(TabMenu { pane: 3, ix: 1, show: "b".into(), picked: None });
    assert_eq!(t.tab_menu_target(), None);
}

#[test]
fn a_thread_dropped_on_a_header_joins_the_pane_as_a_tab() {
    let mut t = Tiling::default();
    *t.root.pane_mut(3).unwrap() = conv(3);
    // On a one-tab pane's header (no strip): a second tab, shown.
    assert!(t.put_dropped(3, "thread:b", None));
    let p = t.root.pane(3).unwrap();
    assert_eq!((p.tab_shows(), p.current_tab()), (vec!["thread:t3", "thread:b"], 1));
    // On a strip's first tab: before it.
    assert!(t.put_dropped(3, "thread:c", Some(0)));
    let p = t.root.pane(3).unwrap();
    assert_eq!((p.tab_shows(), p.current_tab()), (vec!["thread:c", "thread:t3", "thread:b"], 0));
    // Dropped again: no second copy, its tab comes to the front.
    assert!(t.put_dropped(3, "thread:b", None));
    let p = t.root.pane(3).unwrap();
    assert_eq!((p.tab_count(), p.current_tab()), (3, 2));
    // A pane that shows nothing yet just shows it.
    *t.root.pane_mut(3).unwrap() = Pane::new(3, "");
    assert!(t.put_dropped(3, "thread:d", None));
    assert_eq!(t.root.pane(3).unwrap().tab_shows(), ["thread:d"]);
    assert!(!t.put_dropped(99, "thread:d", None), "no such pane");
}

#[test]
fn a_thread_dragged_over_a_pane_shows_the_tab_it_would_become() {
    let mut t = Tiling::default();
    *t.root.pane_mut(3).unwrap() = conv(3);
    let pane = |t: &Tiling| t.root.pane(3).unwrap().clone();
    assert_eq!(t.incoming_tab(&pane(&t)), None, "nothing dragged");
    // Over the pane: a new tab, as nothing in it shows that thread.
    over_strip(&mut t, 3, "thread:b");
    assert_eq!(t.incoming_tab(&pane(&t)), Some("thread:b"));
    assert_eq!(t.landing_tab(&pane(&t)), None);
    // Over another pane: not this one's.
    over_strip(&mut t, 2, "thread:b");
    assert_eq!(t.incoming_tab(&pane(&t)), None);
    // A thread it shows already: no new tab, its tab comes forward.
    over_strip(&mut t, 3, "thread:t3");
    assert_eq!(t.incoming_tab(&pane(&t)), None);
    assert_eq!(t.landing_tab(&pane(&t)), Some(0));
}

fn over_strip(t: &mut Tiling, pane: u32, reference: &str) {
    t.ref_hover = Some(RefHover { reference: reference.into(), over: RefOver::Strip(pane) });
}

#[test]
fn select_tab_switches_command_pane_and_ignores_missing_or_current() {
    let mut t = Tiling::default();
    let shows = ["t1", "t2", "t3", "t4", "t5", "t6", "t7", "t8", "t9", "t10", "t11"];
    *t.root.pane_mut(3).unwrap() = {
        let mut p = tabbed(&shows, 0);
        p.id = 3;
        p
    };
    // Already showing tab 0: no-op, doesn't dismiss open state.
    t.confirm_close = Some(3);
    assert_eq!(t.select_tab(0), None);
    assert_eq!(t.confirm_close, Some(3));
    // Out of range: no-op.
    assert_eq!(t.select_tab(11), None);
    assert_eq!(t.confirm_close, Some(3));
    // Valid index (including 9 for ⌘0): switches and clears open menus/confirm.
    t.tab_menu = Some(TabMenu { pane: 3, ix: 0, show: "t1".into(), picked: None });
    assert_eq!(t.select_tab(9), Some((3, "t10".into())));
    assert_eq!(t.root.pane(3).unwrap().current_tab(), 9);
    assert_eq!(t.confirm_close, None);
    assert_eq!(t.tab_menu, None);
    // Sidebar focused: still acts on the command pane.
    t.focused = 2;
    assert_eq!(t.select_tab(1), Some((3, "t2".into())));
    assert_eq!(t.root.pane(3).unwrap().current_tab(), 1);
    assert_eq!(t.focused, 3);
}

#[test]
fn tab_strip_tooltips_show_cmd_digits_up_to_ten() {
    let mut t = Tiling::default();
    let shows = ["t1", "t2", "t3", "t4", "t5", "t6", "t7", "t8", "t9", "t10", "t11"];
    let mut pane = tabbed(&shows, 0);
    pane.id = 3;
    *t.root.pane_mut(3).unwrap() = pane.clone();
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
        widths: Vec::new(),
        glow: None,
        bare: false,
        numbered: Vec::new(),
        workspace: 0,
        dragging: None,
    };
    let nodes = t.tab_strip(&pane, false, false, 0., &cx).into_nodes();
    let tooltips: Vec<&str> = nodes
        .iter()
        .filter(|n| {
            n.on.iter().any(|h| h.event == EventKind::Click && h.action.starts_with("tab-go:3:"))
        })
        .filter_map(|n| n.tooltip.as_deref())
        .collect();
    assert_eq!(tooltips.len(), 11);
    assert_eq!(tooltips[0], "t1  ⌘1");
    assert_eq!(tooltips[8], "t9  ⌘9");
    assert_eq!(tooltips[9], "t10  ⌘0");
    assert_eq!(tooltips[10], "t11");
}

#[test]
fn a_new_tab_goes_at_the_end_of_the_strip() {
    for at in 0..3 {
        let mut p = tabbed(&["a", "b", "c"], at);
        p.add_last_tab("d");
        assert_eq!(p.tab_shows(), ["a", "b", "c", "d"], "showing {at}");
        assert_eq!((p.current_tab(), p.show.as_str()), (3, "d"));
    }
}

fn empty_ctx(widths: Vec<(u32, f32)>) -> Ctx<'static> {
    Ctx {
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
        widths,
        glow: None,
        bare: false,
        numbered: Vec::new(),
        workspace: 0,
        dragging: None,
    }
}

#[test]
fn tab_strip_scroll_box_holds_tabs_in_strip_order_for_scroll_to_child() {
    let mut t = Tiling::default();
    let shows = ["t1", "t2", "t3", "t4", "t5"];
    let mut pane = tabbed(&shows, 3);
    pane.id = 3;
    *t.root.pane_mut(3).unwrap() = pane.clone();
    let cx = empty_ctx(vec![(3, 600.)]);
    let nodes = t.tab_strip(&pane, false, false, 0., &cx).into_nodes();

    let scroll = nodes
        .iter()
        .find(|n| n.id.as_deref() == Some("tab-strip-scroll-3"))
        .expect("tab strip has a scrolling container");
    assert!(scroll.style.iter().any(|s| matches!(s, Style::ScrollX)));
    assert_eq!(scroll.children.len(), shows.len());
    for (ix, &child_idx) in scroll.children.iter().enumerate() {
        let child = &nodes[child_idx as usize];
        let click =
            child.on.iter().find(|h| h.event == EventKind::Click).map(|h| h.action.as_str());
        assert_eq!(click, Some(format!("tab-go:3:{ix}").as_str()));
    }
    assert_eq!(t.tab_strip_scroll_target(3), Some(("tab-strip-scroll-3".into(), 3)));
}

#[test]
fn tab_strip_overflow_button_appears_only_when_tabs_overflow() {
    let mut t = Tiling::default();
    let shows = ["t1", "t2", "t3", "t4", "t5", "t6", "t7", "t8"];
    let mut pane = tabbed(&shows, 7);
    pane.id = 3;
    *t.root.pane_mut(3).unwrap() = pane.clone();

    // Wide pane: 8 * 96 + 7 * 2 = 782 px fits easily in 900 px.
    let wide = t.tab_strip(&pane, false, false, 0., &empty_ctx(vec![(3, 900.)])).into_nodes();
    assert!(
        !wide
            .iter()
            .any(|n| n.on.iter().any(|h| h.event == EventKind::Click && h.action == "tab-list:3")),
        "overflow button should not appear when tabs fit"
    );

    // Narrow pane: 782 px > 600 - 20 - 24 = 556 px -> overflows.
    let narrow = t.tab_strip(&pane, false, false, 0., &empty_ctx(vec![(3, 600.)])).into_nodes();
    let overflow_btn = narrow
        .iter()
        .find(|n| n.on.iter().any(|h| h.event == EventKind::Click && h.action == "tab-list:3"))
        .expect("overflow button should appear when tabs overflow");
    assert_eq!(overflow_btn.tooltip.as_deref(), Some("All tabs  ⌥⌘T"));
}

#[test]
fn tab_strip_overflows_accounts_for_traffic_lights_and_bare_mode() {
    // 4 local tabs: 4 * 96 + 3 * 2 = 390 px.
    let needed = 4. * LOCAL_TAB_MIN_W + 3. * 2.;
    // 450 px without traffic lights: 450 - 10 - 10 - 24 - 2 (border) - 4 (slack) = 400 px -> fits.
    assert!(!tab_strip_overflows(450., false, 0., false, needed));
    // Within 4 px of the raw inner width (438 - 44 = 394 px): border + slack tips it into overflow.
    assert!(tab_strip_overflows(438., false, 0., false, needed));
    // With traffic lights (88 px left): 450 - 88 - 10 - 24 - 2 - 4 = 322 px -> overflows.
    assert!(tab_strip_overflows(450., true, 0., false, needed));
    // In focus mode (bare, 26 px exit button): 450 - 10 - 10 - 24 - 26 - 4 = 376 px -> overflows.
    assert!(tab_strip_overflows(450., false, 0., true, needed));
    // Room left at the right for the window's buttons (off the Mac) takes from the tabs too.
    assert!(tab_strip_overflows(450., false, 186., false, needed));
}

#[test]
fn tab_matches_query_checks_name_title_and_computer() {
    assert!(tab_matches_query(None, "Alpha", None, ""));
    assert!(tab_matches_query(None, "Alpha", None, "alp"));
    assert!(tab_matches_query(Some("Custom"), "Alpha", None, "cust"));
    assert!(tab_matches_query(Some("Custom"), "Alpha", None, "ALP"));
    assert!(tab_matches_query(None, "Alpha", Some("Ada's MacBook"), "macbook"));
    assert!(!tab_matches_query(Some("Custom"), "Alpha", Some("Ada's MacBook"), "beta"));
}

#[test]
fn tab_list_rows_omits_computer_from_filter_when_all_tabs_share_one_computer() {
    let remote_only =
        tabbed(&["remote:srv1:panel:hal.files/files", "remote:srv1:panel:hal.tasks/tasks"], 0);
    let title = |s: &str| s.rsplit('/').next().unwrap_or(s).to_owned();
    let computer =
        |s: &str| hal_sdk::remote::pane_server(s).map(|_| "Ada's MacBook Pro".to_owned());
    // All tabs on one computer: their marks and name matching are omitted.
    let rows = tab_list_rows_with(&remote_only, "ada", title, computer);
    assert!(rows.is_empty());
    let all = tab_list_rows_with(&remote_only, "", title, computer);
    assert_eq!(all.len(), 2);
    assert!(all.iter().all(|r| r.detail.is_none()));
    assert!(all.iter().all(|r| !r.computer));

    // Mixed local + remote tabs: the mark is present and the name matches.
    let mixed = tabbed(&["panel:hal.files/files", "remote:srv1:panel:hal.tasks/tasks"], 0);
    let rows = tab_list_rows_with(&mixed, "ada", title, computer);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].ix, 1);
    assert_eq!(rows[0].detail, None);
    assert!(rows[0].computer);
}

#[test]
fn tab_with_ancestor_targets_the_new_tab_for_scrolling() {
    let mut t = Tiling::default();
    let mut pane = tabbed(&["thread:parent", "thread:other"], 0);
    pane.id = 3;
    *t.root.pane_mut(3).unwrap() = pane;
    assert_eq!(t.tab_with_ancestor(3, "thread:child"), Some(3));
    let expected = u32::try_from(t.root.pane(3).unwrap().current_tab()).unwrap();
    assert_eq!(t.root.pane(3).unwrap().show, "thread:child");
    assert_eq!(t.tab_strip_scroll_target(3), Some(("tab-strip-scroll-3".into(), expected)));
}

/// What the host says thread `id` is doing: `working` live subthreads, and
/// whether it's idle with a finished turn the user hasn't seen.
fn activity(id: &str, working: u32, idle_unseen: bool) -> (String, host::ThreadState) {
    let state = host::ThreadState {
        status: None,
        running: false,
        waiting: None,
        idle_unseen,
        subthreads_working: working,
        subthreads_waiting: None,
    };
    (id.to_owned(), state)
}

fn tips((el, n): (El, usize)) -> (Vec<String>, usize) {
    let tips: Vec<String> = el.into_nodes().into_iter().filter_map(|n| n.tooltip).collect();
    (tips, n)
}

const REMOTE: &str = "remote:0123456789abcdef:t1";

#[test]
fn header_keeps_asked_after_reading_and_only_shows_finished_for_ordinary_completions() {
    let mut t = Tiling::default();
    let pane = t.root.pane_mut(3).unwrap();
    pane.show = "thread:q".into();
    let labels = |kind, label: &str, unseen| {
        let mut cx = empty_ctx(Vec::new());
        let (id, mut state) = activity("q", 0, unseen);
        state.status = Some(EntryStatus { kind, label: label.into() });
        cx.activity = OnceCell::from(HashMap::from([(id, state)]));
        let nodes = t.header(t.root.pane(3).unwrap(), false, false, &cx).into_nodes();
        let has = |label: &str| {
            nodes.iter().any(|n| matches!(&n.kind, NodeKind::Text(t) if t.content == label))
        };
        (has("Asked you"), has("Finished"))
    };
    assert_eq!(labels(StatusKind::Done, "Asked you", true), (true, false));
    assert_eq!(labels(StatusKind::Done, "Asked you", false), (true, false));
    assert_eq!(labels(StatusKind::Done, "Finished", true), (false, true));
    assert_eq!(labels(StatusKind::Question, "Waiting for your answer", false), (false, false));
}

#[test]
fn cramped_headers_keep_the_completion_icon_until_only_a_sliver_remains() {
    let mut t = Tiling::default();
    t.root.pane_mut(3).unwrap().show = "thread:q".into();
    for label in ["Asked you", "Finished"] {
        for (width, show_icon) in [(200., true), (70., false)] {
            let mut cx = empty_ctx(vec![(3, width)]);
            let (id, mut state) = activity("q", 0, true);
            state.status = Some(EntryStatus { kind: StatusKind::Done, label: label.into() });
            cx.activity = OnceCell::from(HashMap::from([(id, state)]));
            let nodes = t.header(t.root.pane(3).unwrap(), false, false, &cx).into_nodes();
            assert!(
                !nodes.iter().any(|n| matches!(&n.kind, NodeKind::Text(t) if t.content == label))
            );
            assert_eq!(
                nodes
                    .iter()
                    .any(|n| n.tooltip.as_deref().is_some_and(|tip| tip.contains("dismiss"))),
                show_icon
            );
        }
    }
}

#[test]
fn a_finished_thread_with_working_subthreads_shows_both_marks_on_its_tab() {
    let status = |kind, label: &str| EntryStatus { kind, label: label.into() };
    let mut cx = empty_ctx(Vec::new());
    cx.activity = OnceCell::from(HashMap::from([
        activity("p", 2, true),
        activity("q", 0, true),
        activity(REMOTE, 1, true),
    ]));
    let asked = status(StatusKind::Done, "Asked you");
    assert_eq!(tips(cx.tab_marks("thread:q", &asked)), (vec!["Asked you".to_owned()], 1));
    assert_eq!(
        tips(cx.tab_marks(&format!("thread:{REMOTE}"), &asked)),
        (vec!["1 subthread working".to_owned(), "Asked you".to_owned()], 2)
    );
    let done = status(StatusKind::Done, "Finished");
    assert_eq!(
        tips(cx.tab_marks("thread:p", &done)),
        (vec!["2 subthreads working".to_owned(), "Finished".to_owned()], 2)
    );
    // A paired computer's thread pairs its marks the same way.
    assert_eq!(
        tips(cx.tab_marks(&format!("thread:{REMOTE}"), &done)),
        (vec!["1 subthread working".to_owned(), "Finished".to_owned()], 2)
    );
    // No working subthreads, not finished, or unknown: the status's mark alone.
    assert_eq!(tips(cx.tab_marks("thread:q", &done)), (vec!["Finished".to_owned()], 1));
    assert_eq!(tips(cx.tab_marks("thread:gone", &done)), (vec!["Finished".to_owned()], 1));
    let working = status(StatusKind::SubthreadsWorking, "2 subthreads working");
    assert_eq!(
        tips(cx.tab_marks("thread:p", &working)),
        (vec!["2 subthreads working".to_owned()], 1)
    );
    assert_eq!(tips(cx.tab_marks("panel:x", &done)), (vec!["Finished".to_owned()], 1));
}

#[test]
fn an_unseen_parent_whose_subthread_waits_keeps_its_check_on_tab_and_header() {
    let mut cx = empty_ctx(Vec::new());
    cx.activity = OnceCell::from(HashMap::from([
        activity("p", 0, true),
        activity("seen", 0, false),
        activity(REMOTE, 0, true),
    ]));
    let waiting = EntryStatus {
        kind: StatusKind::Attention,
        label: "Subthread waiting for permission".into(),
    };
    // Idle and unseen, here or on a paired computer: the subthread's mark,
    // then the check.
    for show in ["thread:p".to_owned(), format!("thread:{REMOTE}")] {
        assert_eq!(
            tips(cx.tab_marks(&show, &waiting)),
            (vec!["Subthread waiting for permission".to_owned(), "Finished".to_owned()], 2)
        );
    }
    // Seen, unknown, or not a thread: the status's mark alone.
    for show in ["thread:seen", "thread:gone", "panel:p"] {
        assert_eq!(
            tips(cx.tab_marks(show, &waiting)),
            (vec!["Subthread waiting for permission".to_owned()], 1)
        );
    }

    // The header's finished highlight: Done, or a wait over an idle unseen turn.
    assert!(header_finished(Some(StatusKind::Done), || unreachable!()));
    assert!(header_finished(Some(StatusKind::Question), || true));
    assert!(!header_finished(Some(StatusKind::Decision), || false));
    assert!(!header_finished(Some(StatusKind::SubthreadsWorking), || unreachable!()));
    assert!(!header_finished(None, || unreachable!()));
}

#[test]
fn a_tab_takes_a_thread_status_from_the_activity_and_the_rest_from_the_catalog() {
    let item = |reference: &str, kind| CatalogItem {
        plugin: "hal".into(),
        entry: CatalogEntry {
            reference: reference.into(),
            title: reference.into(),
            icon: None,
            detail: None,
            busy: false,
            status: Some(EntryStatus { kind, label: String::new() }),
            keywords: Vec::new(),
            resolves_in_place: false,
        },
    };
    // The catalog's thread entry is ignored: the activity says it all.
    let items = vec![
        item("thread:a", StatusKind::Background),
        item("terminal:1", StatusKind::Failed),
        item("terminal:2", StatusKind::Info),
    ];
    let catalog_index = CatalogIndex::new(&items);
    let mut cx = empty_ctx(Vec::new());
    cx.catalog = &catalog_index;
    let (id, mut state) = activity(REMOTE, 0, false);
    state.status = Some(EntryStatus { kind: StatusKind::Working, label: "Working".into() });
    let (a, mut local) = activity("a", 0, false);
    local.status = Some(EntryStatus { kind: StatusKind::Done, label: "Finished".into() });
    cx.activity = OnceCell::from(HashMap::from([(id, state), (a, local)]));
    let kind = |show: &str| cx.status(show).map(|s| s.kind);
    assert_eq!(kind(&format!("thread:{REMOTE}")), Some(StatusKind::Working));
    assert_eq!(kind("thread:a"), Some(StatusKind::Done));
    assert_eq!(kind("thread:gone"), None);
    assert_eq!(kind("terminal:1"), Some(StatusKind::Failed));
    // An info dot never shows on a tab.
    assert_eq!(kind("terminal:2"), None);
}
