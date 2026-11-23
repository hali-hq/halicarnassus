use super::*;

fn item(reference: &str, title: &str) -> CatalogItem {
    CatalogItem {
        plugin: "hal".into(),
        entry: CatalogEntry { reference: reference.into(), title: title.into(), icon: None, detail: None, busy: false, status: None },
    }
}

fn refs<'a>(rows: &[PickRow<'a>]) -> Vec<&'a str> {
    rows.iter()
        .map(|r| match r.pick {
            Pick::NewThread(_) => "new",
            Pick::Item(i) => i.entry.reference.as_str(),
        })
        .collect()
}

/// What a picker lists, with no projects to start threads in.
fn items<'a>(catalog: &'a [CatalogItem], query: &str, ranking: &Ranking) -> Vec<PickRow<'a>> {
    picker_items(catalog, query, ranking, &NewIn::default())
}

/// Ranked only by where the user went: nothing live, nothing open.
fn visited<'a>(recent: &'a [String], active: Option<&'a str>) -> Ranking<'a> {
    Ranking { recent, active, live: &[], open: &[] }
}

#[test]
fn picker_lists_new_then_recent_then_panels_open_and_conversations() {
    let mut catalog: Vec<CatalogItem> = (0..40).map(|n| item(&format!("thread:t{n}"), &format!("Thread {n}"))).collect();
    catalog.push(item("panel:hal.composer/composer", "Composer"));
    catalog.push(item("panel:hal.files/files", "Files"));
    catalog.push(item("terminal:term-1", "zsh"));
    catalog.push(item("terminal:term-2", "zsh"));
    // Went to term-2, then t5, then Files; t3 is active.
    let recent: Vec<String> = ["panel:hal.files/files", "thread:t5", "terminal:term-2", "gone:x"].map(String::from).into();
    let rows = items(&catalog, "", &visited(&recent, Some("thread:t3")));
    let all = refs(&rows);
    assert_eq!(&all[..5], ["new", "thread:t3", "panel:hal.files/files", "thread:t5", "terminal:term-2"]);
    assert_eq!(rows[1].section, Section::Recent);
    // Then what's left: the terminal, then 30 conversations (not the recent ones).
    assert_eq!(all[5], "terminal:term-1");
    assert_eq!(all[6], "thread:t0");
    assert_eq!(all.len(), 6 + SHOWN_CONVERSATIONS);
    assert!(!all[6..].contains(&"thread:t3") && !all[6..].contains(&"thread:t5"));
    // Searching looks through everything; recent wins a close call.
    assert_eq!(refs(&items(&catalog, "thread 39", &visited(&recent, None)))[0], "thread:t39");
    assert_eq!(refs(&items(&catalog, "zsh", &visited(&recent, None)))[..2], ["terminal:term-2", "terminal:term-1"]);
    assert_eq!(refs(&items(&catalog, "new thr", &visited(&recent, None)))[0], "new");
    assert!(items(&catalog, "composer", &visited(&recent, None)).is_empty());
}

#[test]
fn picker_leaves_out_what_is_open_and_lists_live_threads_first() {
    let catalog: Vec<CatalogItem> = ["thread:a", "thread:b", "thread:c", "thread:d", "thread:e", "panel:hal.files/files"]
        .into_iter()
        .map(|r| item(r, r))
        .collect();
    // Went to Files, then a, then b; d and e are live (e started last);
    // a and e are shown in a pane already.
    let recent: Vec<String> = ["panel:hal.files/files", "thread:a", "thread:b"].map(String::from).into();
    let live: Vec<String> = ["thread:e", "thread:d"].map(String::from).into();
    let open: Vec<String> = ["thread:a", "thread:e"].map(String::from).into();
    let ranking = Ranking { recent: &recent, active: Some("thread:a"), live: &live, open: &open };
    let rows = items(&catalog, "", &ranking);
    // What's open is still listed with its kind, to go to.
    assert_eq!(refs(&rows), ["new", "thread:d", "panel:hal.files/files", "thread:b", "thread:a", "thread:c", "thread:e"]);
    assert_eq!(rows.iter().map(|r| r.section).collect::<Vec<_>>()[..4], [
        Section::Actions,
        Section::Live,
        Section::Recent,
        Section::Recent,
    ]);
    assert!(rows[4..].iter().all(|r| r.section == Section::Conversations));
    // A live thread you were in lately is listed once, as live.
    let live: Vec<String> = vec!["thread:b".into()];
    let ranking = Ranking { recent: &recent, active: None, live: &live, open: &[] };
    let rows = items(&catalog, "", &ranking);
    assert_eq!(refs(&rows)[..5], ["new", "thread:b", "panel:hal.files/files", "thread:a", "thread:c"]);
    assert_eq!(rows[1].section, Section::Live);
    // Searching ranks a live thread like a recent one, open or not.
    let live: Vec<String> = vec!["thread:e".into()];
    let ranking = Ranking { recent: &[], active: None, live: &live, open: &open };
    assert_eq!(refs(&items(&catalog, "thread", &ranking))[0], "thread:e");
}

#[test]
fn picking_what_another_pane_shows_shows_it_here_too() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.pane_mut(3).unwrap().show = "panel:hal.files/files".into();
    t.root.insert(3, Pane::new(10, ""), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    t.elsewhere = vec!["thread:z".into()];
    // The new, empty pane shows it as well, and has focus; the other is untouched.
    assert!(t.put_in(10, "panel:hal.files/files"));
    assert_eq!(t.root.pane(10).unwrap().show, "panel:hal.files/files");
    assert_eq!(t.root.pane(3).unwrap().show, "panel:hal.files/files");
    assert_eq!(t.command_pane(), 10);
    // Likewise for what another workspace shows: no switching there.
    t.root.pane_mut(10).unwrap().add_tab("");
    assert!(t.put_in(10, "thread:z"));
    assert_eq!(t.root.pane(10).unwrap().tab_shows(), ["panel:hal.files/files", "thread:z"]);
}

#[test]
fn launchers_follow_new_thread_and_are_never_places() {
    let catalog = vec![
        item("thread:t1", "Thread 1"),
        item("terminal:term-1", "zsh"),
        item("terminal:new", "New terminal"),
        item("about:new", "New web page"),
    ];
    // Even if one was visited, it's listed as a launcher, not as recent.
    let recent: Vec<String> = ["about:new", "terminal:term-1"].map(String::from).into();
    let rows = items(&catalog, "", &visited(&recent, None));
    assert_eq!(refs(&rows)[..4], ["new", "terminal:new", "about:new", "terminal:term-1"]);
    assert!(rows[..3].iter().all(|r| r.section == Section::Actions));
    assert_eq!(refs(&items(&catalog, "web page", &visited(&recent, None)))[0], "about:new");
    // A pane that showed one has no history of it.
    let mut pane = Pane::new(1, "about:new");
    pane.navigate("about:blank#1");
    assert!(pane.back.is_empty());
    assert!(is_launcher("terminal:new") && !is_launcher("terminal:term-1") && !is_launcher("new"));
}

#[test]
fn picker_rows_count_the_section_headings() {
    let catalog = vec![
        item("thread:a", "A"),
        item("thread:b", "B"),
        item("panel:hal.files/files", "Files"),
        item("terminal:t1", "zsh"),
    ];
    let recent = vec!["thread:b".to_owned()];
    let rows = items(&catalog, "", &visited(&recent, None));
    assert_eq!(refs(&rows), ["new", "thread:b", "panel:hal.files/files", "terminal:t1", "thread:a"]);
    // New (no heading), Recent: [heading, B], Panels: [heading, Files],
    // Open: [heading, zsh], Conversations: [heading, A].
    assert_eq!((0..5).map(|ix| picker_row(&rows, ix, false)).collect::<Vec<_>>(), vec![0, 1, 3, 5, 7]);
    assert_eq!(picker_row(&rows, 3, true), 3);
}

fn project(path: &str, name: &str, threads: &[&str]) -> Project {
    Project { path: path.into(), name: name.into(), threads: threads.iter().map(|t| (*t).to_owned()).collect() }
}

fn new_thread_paths<'a>(rows: &[PickRow<'a>]) -> Vec<Option<&'a str>> {
    rows.iter()
        .filter_map(|r| match r.pick {
            Pick::NewThread(p) => Some(p.map(|p| p.path.as_str())),
            Pick::Item(_) => None,
        })
        .collect()
}

#[test]
fn new_thread_goes_to_the_picked_project_else_the_usual_one() {
    let projects = [project("/a", "alpha", &["t1"]), project("/b", "beta", &["t2"]), project("/c", "gamma", &[])];
    fn at<'a>(n: NewIn<'a>) -> Option<&'a str> {
        n.current().map(|p| p.path.as_str())
    }
    // Tab's pick, then the workspace's, then the active thread's, then the first.
    assert_eq!(at(NewIn::pick(&projects, Some("/c"), Some("/a"), Some("t2"))), Some("/c"));
    assert_eq!(at(NewIn::pick(&projects, None, Some("/a"), Some("t2"))), Some("/a"));
    assert_eq!(at(NewIn::pick(&projects, Some("/gone"), Some("/gone"), Some("t2"))), Some("/b"));
    assert_eq!(at(NewIn::pick(&projects, None, None, None)), Some("/a"));
    assert_eq!(at(NewIn::pick(&[], None, None, Some("t2"))), None);
    // Tab goes round the list, either way.
    let new_in = NewIn::pick(&projects, None, None, Some("t2"));
    assert_eq!(new_in.next(true).map(|p| p.path.as_str()), Some("/c"));
    assert_eq!(NewIn::pick(&projects, Some("/c"), None, None).next(true).map(|p| p.path.as_str()), Some("/a"));
    assert_eq!(NewIn::pick(&projects, Some("/a"), None, None).next(false).map(|p| p.path.as_str()), Some("/c"));
}

#[test]
fn picker_offers_a_new_thread_in_each_matching_project() {
    let projects = [project("/a", "alpha", &[]), project("/b", "beta", &["t2"])];
    let catalog = vec![item("thread:t2", "Fix the build")];
    let new_in = NewIn::pick(&projects, None, None, Some("t2"));
    let none = visited(&[], None);
    // Nothing typed: one "New thread", in the active thread's project.
    assert_eq!(new_thread_paths(&picker_items(&catalog, "", &none, &new_in)), [Some("/b")]);
    // "New thread" matches every project, the current one first.
    assert_eq!(new_thread_paths(&picker_items(&catalog, "new thread", &none, &new_in)), [Some("/b"), Some("/a")]);
    // A project's name finds a "New thread" there.
    let rows = picker_items(&catalog, "alpha", &none, &new_in);
    assert_eq!(new_thread_paths(&rows), [Some("/a")]);
    assert_eq!(refs(&rows), ["new"]);
    // No projects: a plain "New thread", for the host to place.
    assert_eq!(new_thread_paths(&items(&catalog, "new", &none)), [None]);
}

#[test]
fn picker_fields_name_their_pane() {
    assert_eq!(picker_input(&filter_id(7)), Some(7));
    assert_eq!(picker_input("composer:abc"), None);
}

#[test]
fn titles_never_show_bare_ids() {
    let cx = Ctx { catalog: Vec::new(), recent: OnceCell::new(), active: OnceCell::new(), live: OnceCell::new(), open: Vec::new(), panes: 1, focused: 0, ghost: None, widths: Vec::new(), islands: false, bare: false };
    assert_eq!(cx.title("terminal:term-2"), "Terminal");
    assert_eq!(cx.title("file:/a/b/c.rs"), "c.rs");
    assert_eq!(cx.title("panel:hal.files/files"), "files");
    assert_eq!(cx.title("me.todo:42"), "todo");
}
