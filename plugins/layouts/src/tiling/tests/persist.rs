use super::*;

#[test]
fn an_unreadable_tile_leaves_out_only_itself() {
    // Sidebar (2) · 3 · 10, then 10 made unreadable.
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Horizontal, false, &mut next);
    let text = t.to_json().to_string().replace(r#""pane":10"#, r#""pane":"ten""#);
    let back = Tiling::from_json(&Value::parse(&text).unwrap()).unwrap();
    assert_eq!(ids(&back), vec![2, 3]);
    let shares: f32 = sizes(&back).iter().flatten().sum();
    assert!((shares - 1.).abs() < 1e-4, "{:?}", sizes(&back));
}

#[test]
fn tabs_round_trip_through_json() {
    let mut t = Tiling::default();
    let mut p = tabbed(&["thread:a", "file:/b", "terminal:c"], 1);
    p.navigate("file:/b2");
    p.id = 3;
    *t.root.pane_mut(3).unwrap() = p;
    let back = Tiling::from_json(&t.to_json()).unwrap();
    let p = back.root.pane(3).unwrap();
    assert_eq!(p.tab_shows(), ["thread:a", "file:/b2", "terminal:c"]);
    assert_eq!(p.current_tab(), 1);
    assert!(p.can_step(false));
    // Background tabs count for `shows`, and only they are hidden.
    assert!(back.shows("terminal:c"));
    assert_eq!(back.hidden_references(), ["thread:a", "terminal:c"]);
}

#[test]
fn history_round_trips_through_json() {
    let mut p = Pane::new(3, "thread:a");
    p.navigate("thread:b");
    p.navigate("thread:c");
    p.step(false, |_| true);
    let back =
        Tile::from_json(&Value::parse(&Tile::Pane(p.clone()).to_json().to_string()).unwrap())
            .unwrap();
    let Tile::Pane(q) = back else { panic!() };
    assert_eq!((q.show, q.back, q.forward), (p.show, p.back, p.forward));
}

#[test]
fn round_trips_through_json() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Vertical, false, &mut next);
    t.root.pane_mut(10).unwrap().show = "thread:abc".into();
    let back = Tiling::from_json(&Value::parse(&t.to_json().to_string()).unwrap()).unwrap();
    assert_eq!(ids(&back), ids(&t));
    assert_eq!(back.root.pane(10).unwrap().show, "thread:abc");
    assert!(back.next_id > 10);
}

#[test]
fn reads_tiles_saved_before_references() {
    let old = r#"{"root":{"split":1,"axis":"horizontal","sizes":[0.2,0.8],"children":[
        {"pane":2,"panel":"hal.sidebar/threads"},{"pane":3,"conversation":null},{"pane":4,"conversation":"abc"}]},
        "focused":4}"#;
    let t = Tiling::from_json(&Value::parse(old).unwrap()).unwrap();
    let shows: Vec<String> =
        ids(&t).iter().map(|id| t.root.pane(*id).unwrap().show.clone()).collect();
    assert_eq!(shows, ["panel:hal.sidebar/threads", "thread:", "thread:abc"]);
    assert_eq!(t.recent, [4]);
}

#[test]
fn a_closed_panes_id_is_not_given_out_again_after_reloading() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, conv(10), Axis::Vertical, false, &mut next);
    t.next_id = 11;
    t.close(10);
    // Pane 10 is gone, but a new pane mustn't be 10: plugins keep state
    // keyed by its slot (`pane-10`).
    let back = Tiling::from_json(&Value::parse(&t.to_json().to_string()).unwrap()).unwrap();
    assert!(back.root.pane(10).is_none());
    assert_eq!(back.next_id, 11);
}

#[test]
fn the_old_tabbed_terminal_panel_becomes_a_new_terminal() {
    let mut p = tabbed(&["panel:hal.terminal/terminal", "thread:a"], 1);
    p.navigate("thread:b");
    p.back.push("panel:hal.terminal/terminal".into());
    let back =
        Tile::from_json(&Value::parse(&Tile::Pane(p).to_json().to_string()).unwrap()).unwrap();
    let Tile::Pane(q) = back else { panic!() };
    assert_eq!(q.tab_shows()[0], TERMINAL);
    assert!(q.back.iter().all(|b| b != "panel:hal.terminal/terminal"));
}

#[test]
fn a_saved_tasks_pane_shows_the_github_issues() {
    let p = tabbed(&["panel:halicarnassus.tasks/tasks", "thread:a"], 1);
    let back =
        Tile::from_json(&Value::parse(&Tile::Pane(p).to_json().to_string()).unwrap()).unwrap();
    let Tile::Pane(q) = back else { panic!() };
    assert_eq!(q.tab_shows()[0], ISSUES);
    assert_eq!(q.tab_shows()[1], "thread:a");
}
