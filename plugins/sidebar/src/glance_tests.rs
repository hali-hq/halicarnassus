use super::*;

fn thread(id: &str, title: &str) -> ThreadSummary {
    ThreadSummary {
        id: id.into(),
        title: Some(title.into()),
        cwd: "/p".into(),
        status: ThreadStatus::Idle,
        updated_at: 10,
        needs_input: false,
        pending_question: false,
        plugin_source: None,
        parent: None,
        background: false,
    }
}

fn glance(rows: &[(&str, Bucket)]) -> Glance {
    Glance {
        rows: rows.iter().map(|(id, b)| ((*id).to_owned(), *b)).collect(),
        ..Glance::default()
    }
}

#[test]
fn keys_move_open_jump_clear_and_close() {
    let mut g = glance(&[("a", Bucket::NeedsYou), ("b", Bucket::Asked), ("c", Bucket::Finished)]);
    assert_eq!(g.key("enter"), Act::Open("a".into(), false));
    assert_eq!(g.key("down"), Act::Moved);
    assert_eq!(g.key("cmd-enter"), Act::Open("b".into(), true));
    assert_eq!(g.key("backspace"), Act::Clear("b".into(), Bucket::Asked));
    g.key("down");
    g.key("down");
    assert_eq!(g.selected, 2, "stops at the last row");
    g.key("up");
    assert_eq!(g.selected, 1);
    assert_eq!(g.key("3"), Act::Open("c".into(), false));
    assert_eq!(g.key("4"), Act::Nothing, "no fourth row");
    assert_eq!(g.key("escape"), Act::Close);
    assert_eq!(g.key("cmd-j"), Act::Close);
}

#[test]
fn the_workers_key_toggles_them_and_the_footer_says_which() {
    let mut g =
        Glance { workers_keys: vec!["cmd-shift-b".into()], ..glance(&[("a", Bucket::Working)]) };
    assert!(g.intercepted().contains(&"cmd-shift-b"));
    g.query = "sync".into();
    assert!(g.intercepted().contains(&"cmd-shift-b"), "a modifier key, so it never types");
    assert_eq!(g.key("cmd-shift-b"), Act::ToggleWorkers);
    assert_eq!(workers_hint(&g.workers_keys, false).map(|h| h.1), Some("show workers"));
    assert_eq!(workers_hint(&g.workers_keys, true).map(|h| h.1), Some("hide workers"));
    // Unbound in Settings: no key, no hint.
    assert_eq!(workers_hint(&[], false), None);
}

#[test]
fn an_empty_window_does_nothing_on_keys() {
    let mut g = Glance::default();
    for key in ["enter", "cmd-enter", "backspace", "1", "down", "up"] {
        assert!(matches!(g.key(key), Act::Nothing | Act::Moved), "{key}");
    }
    assert_eq!(g.selected, 0);
}

#[test]
fn a_row_that_went_keeps_the_selection_on_a_row() {
    let mut g = glance(&[("a", Bucket::Working), ("b", Bucket::Working)]);
    g.selected = 1;
    // "b" finished and was seen elsewhere, or archived, while it was open.
    g.rows.pop();
    g.clamp();
    assert_eq!(g.selected, 0);
    assert_eq!(g.key("enter"), Act::Open("a".into(), false));
}

#[test]
fn digits_and_backspace_type_once_theres_a_filter() {
    let mut g = Glance::default();
    assert!(g.intercepted().contains(&"1") && g.intercepted().contains(&"backspace"));
    g.query = "sync".into();
    assert!(!g.intercepted().contains(&"1") && !g.intercepted().contains(&"backspace"));
    assert!(g.intercepted().contains(&"enter"));
}

#[test]
fn groups_come_in_order_and_earlier_today_isnt_shown() {
    let (a, b, c, d) = (
        thread("a", "Fix flaky test"),
        thread("b", "Release"),
        thread("c", "Docs"),
        thread("d", "Old"),
    );
    let cand =
        |t, project| Candidate { thread: t, project, asked: false, tasks: Default::default() };
    let candidates = [cand(&a, "orbit"), cand(&b, "orbit"), cand(&c, "lumen"), cand(&d, "lumen")];
    let grouped = Grouped {
        groups: [
            vec![&candidates[1]],
            vec![],
            vec![&candidates[2]],
            vec![&candidates[0]],
            vec![&candidates[3]],
        ],
        older: 0,
        workers: HashMap::new(),
    };
    let order: Vec<(usize, Vec<&str>)> = sections(&grouped)
        .iter()
        .map(|(g, rows)| (*g, rows.iter().map(|c| c.thread.id.as_str()).collect()))
        .collect();
    // Needs you, Working, Finished (GROUPS order).
    assert_eq!(order, [(0, vec!["b"]), (2, vec!["a"]), (3, vec!["c"])]);
}

fn listed(title: &str, project: &str) -> Listed {
    Listed {
        id: title.into(),
        title: title.into(),
        project: project.into(),
        place: project.into(),
        bucket: Bucket::Working,
        need: None,
        subthreads: 0,
        updated_at: 100,
        turn: None,
        workers: Vec::new(),
    }
}

#[test]
fn the_filter_matches_title_or_project() {
    let words = |w: &[&str]| w.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
    let row = listed("Fix flaky test", "orbit");
    assert!(matches(&row, &[]));
    assert!(matches(&row, &words(&["flaky"])));
    assert!(matches(&row, &words(&["orbit", "fix"])));
    assert!(!matches(&row, &words(&["orbit", "release"])));
}

#[test]
fn a_running_row_counts_on_from_when_it_was_built() {
    let mut row = listed("a", "p");
    row.turn = Some((42_000, 1_000));
    assert_eq!(time(&row, 1_000), "now");
    assert_eq!(time(&row, 1_018), "1m");
    row.turn = None;
    assert_eq!(time(&row, 100 + 300), "5m");
}

#[test]
fn rows_without_a_line_say_their_group_and_times_read_short() {
    assert_eq!(fallback(Bucket::NeedsYou, Some(InputNeed::Permission)), "Needs permission");
    assert_eq!(fallback(Bucket::NeedsYou, Some(InputNeed::Question)), "Asks you a question");
    assert_eq!(fallback(Bucket::Asked, None), "Asked a question");
    assert_eq!(fallback(Bucket::Working, None), "Working");
    assert_eq!(fallback(Bucket::Finished, None), "Finished");
    assert_eq!(elapsed(42_000), "now");
    assert_eq!(elapsed(843_000), "14m");
    assert_eq!(elapsed(3_900_000), util::short_age(3_900));
}

#[test]
fn a_finished_threads_background_work_ending_builds_the_list_again() {
    let threads = vec![thread("a", "Coordinator")];
    let state = host::ThreadState {
        status: None,
        running: false,
        waiting: None,
        idle_unseen: true,
        subthreads_working: 0,
        subthreads_waiting: None,
    };
    let activity: HashMap<String, host::ThreadState> = [("a".to_owned(), state)].into();
    let with = |agents: usize| fingerprint(&threads, &[], &activity, move |_| Some((agents, 0)));
    assert_eq!(with(1), with(1), "the same work, the same list");
    assert_ne!(with(1), with(0), "its last background task ended: build again");
}
