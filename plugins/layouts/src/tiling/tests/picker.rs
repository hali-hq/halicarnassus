use super::*;

fn item(reference: &str, title: &str) -> CatalogItem {
    CatalogItem {
        plugin: "hal".into(),
        entry: CatalogEntry {
            reference: reference.into(),
            title: title.into(),
            ..Default::default()
        },
    }
}

fn refs<'a>(rows: &[PickRow<'a>]) -> Vec<&'a str> {
    rows.iter()
        .map(|r| match r.pick {
            Pick::NewThread => "new",
            Pick::Item(i) => i.entry.reference.as_str(),
        })
        .collect()
}

/// Ranked only by where the user went: nothing live, nothing open.
fn visited<'a>(recent: &'a [String], active: Option<&'a str>) -> Ranking<'a> {
    Ranking { recent, active, live: &[], open: &[] }
}

#[test]
fn picker_lists_new_then_recent_then_panels_open_and_conversations() {
    let mut catalog: Vec<CatalogItem> =
        (0..40).map(|n| item(&format!("thread:t{n}"), &format!("Thread {n}"))).collect();
    catalog.push(item("panel:hal.composer/composer", "Composer"));
    catalog.push(item("panel:hal.files/files", "Files"));
    catalog.push(item("terminal:term-1", "zsh"));
    catalog.push(item("terminal:term-2", "zsh"));
    // Went to term-2, then t5, then Files; t3 is active.
    let recent: Vec<String> = ["panel:hal.files/files", "thread:t5", "terminal:term-2", "gone:x"]
        .map(String::from)
        .into();
    let rows = picker_items(&catalog, "", &visited(&recent, Some("thread:t3")));
    let all = refs(&rows);
    assert_eq!(
        &all[..5],
        ["new", "thread:t3", "panel:hal.files/files", "thread:t5", "terminal:term-2"]
    );
    assert_eq!(rows[1].section, Section::Recent);
    // Then what's left: the terminal, then 30 conversations (not the recent ones).
    assert_eq!(all[5], "terminal:term-1");
    assert_eq!(all[6], "thread:t0");
    assert_eq!(all.len(), 6 + SHOWN_CONVERSATIONS);
    assert!(!all[6..].contains(&"thread:t3") && !all[6..].contains(&"thread:t5"));
    // Searching looks through everything; recent wins a close call.
    assert_eq!(
        refs(&picker_items(&catalog, "thread 39", &visited(&recent, None)))[0],
        "thread:t39"
    );
    assert_eq!(
        refs(&picker_items(&catalog, "zsh", &visited(&recent, None)))[..2],
        ["terminal:term-2", "terminal:term-1"]
    );
    assert_eq!(refs(&picker_items(&catalog, "new thr", &visited(&recent, None)))[0], "new");
    assert!(picker_items(&catalog, "composer", &visited(&recent, None)).is_empty());
}

#[test]
fn picker_leaves_out_what_is_open_and_lists_live_threads_first() {
    let catalog: Vec<CatalogItem> =
        ["thread:a", "thread:b", "thread:c", "thread:d", "thread:e", "panel:hal.files/files"]
            .into_iter()
            .map(|r| item(r, r))
            .collect();
    // Went to Files, then a, then b; d and e are live (e started last);
    // a and e are shown in a pane already.
    let recent: Vec<String> =
        ["panel:hal.files/files", "thread:a", "thread:b"].map(String::from).into();
    let live: Vec<String> = ["thread:e", "thread:d"].map(String::from).into();
    let open: Vec<String> = ["thread:a", "thread:e"].map(String::from).into();
    let ranking = Ranking { recent: &recent, active: Some("thread:a"), live: &live, open: &open };
    let rows = picker_items(&catalog, "", &ranking);
    // What's open is still listed with its kind, to go to.
    assert_eq!(
        refs(&rows),
        [
            "new",
            "thread:d",
            "panel:hal.files/files",
            "thread:b",
            "thread:a",
            "thread:c",
            "thread:e"
        ]
    );
    assert_eq!(
        rows.iter().map(|r| r.section).collect::<Vec<_>>()[..4],
        [Section::Actions, Section::Live, Section::Recent, Section::Recent,]
    );
    assert!(rows[4..].iter().all(|r| r.section == Section::Conversations));
    // A live thread you were in lately is listed once, as live.
    let live: Vec<String> = vec!["thread:b".into()];
    let ranking = Ranking { recent: &recent, active: None, live: &live, open: &[] };
    let rows = picker_items(&catalog, "", &ranking);
    assert_eq!(
        refs(&rows)[..5],
        ["new", "thread:b", "panel:hal.files/files", "thread:a", "thread:c"]
    );
    assert_eq!(rows[1].section, Section::Live);
    // Searching ranks a live thread like a recent one, open or not.
    let live: Vec<String> = vec!["thread:e".into()];
    let ranking = Ranking { recent: &[], active: None, live: &live, open: &open };
    assert_eq!(refs(&picker_items(&catalog, "thread", &ranking))[0], "thread:e");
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
    let rows = picker_items(&catalog, "", &visited(&recent, None));
    assert_eq!(refs(&rows)[..4], ["new", "terminal:new", "about:new", "terminal:term-1"]);
    assert!(rows[..3].iter().all(|r| r.section == Section::Actions));
    assert_eq!(refs(&picker_items(&catalog, "web page", &visited(&recent, None)))[0], "about:new");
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
    let rows = picker_items(&catalog, "", &visited(&recent, None));
    assert_eq!(
        refs(&rows),
        ["new", "thread:b", "panel:hal.files/files", "terminal:t1", "thread:a"]
    );
    // New (no heading), Recent: [heading, B], Panels: [heading, Files],
    // Open: [heading, zsh], Conversations: [heading, A].
    assert_eq!(
        (0..5).map(|ix| picker_row(&rows, ix, false)).collect::<Vec<_>>(),
        vec![0, 1, 3, 5, 7]
    );
    assert_eq!(picker_row(&rows, 3, true), 3);
}

#[test]
fn picker_fields_name_their_pane() {
    assert_eq!(picker_input(&filter_id(7)), Some(7));
    assert_eq!(picker_input("composer:abc"), None);
}

#[test]
fn titles_never_show_bare_ids() {
    let cx = Ctx {
        catalog: Vec::new(),
        recent: OnceCell::new(),
        active: OnceCell::new(),
        live: OnceCell::new(),
        threads: OnceCell::new(),
        now: OnceCell::new(),
        computers: OnceCell::new(),
        computer_titles: OnceCell::new(),
        incoming_reference: None,
        open: Vec::new(),
        panes: 1,
        focused: 0,
        ghost: None,
        widths: Vec::new(),
        glow: None,
        bare: false,
        numbered: Vec::new(),
        workspace: 0,
        dragging: None,
    };
    assert_eq!(cx.title("terminal:term-2"), "Terminal");
    assert_eq!(cx.title("file:/a/b/c.rs"), "c.rs");
    assert_eq!(cx.title("panel:hal.files/files"), "files");
    assert_eq!(cx.title("me.todo:42"), "todo");
}

#[test]
fn threads_say_when_they_were_last_active() {
    let thread = |id: &str, status, updated_at| ThreadSummary {
        id: id.into(),
        title: None,
        cwd: "/p".into(),
        status,
        updated_at,
        needs_input: false,
        pending_question: false,
        plugin_source: None,
        parent: None,
        background: false,
    };
    let threads =
        [thread("a", ThreadStatus::Idle, 1_000), thread("b", ThreadStatus::Running, 1_000)];
    assert_eq!(last_active(&threads, "thread:a", 1_300).as_deref(), Some("5 min ago"));
    // Working now: its status says so.
    assert_eq!(last_active(&threads, "thread:b", 1_300), None);
    assert_eq!(last_active(&threads, "thread:c", 1_300), None);
    assert_eq!(last_active(&threads, "panel:hal.files/files", 1_300), None);
}

#[test]
fn picker_resolves_workspace_folder_from_thread_checkout_then_project_never_remote() {
    // Local thread checkout wins over project.
    assert_eq!(
        Tiling::resolve_picker_folder(Some("t1"), Some("/proj"), |_| Some(
            "/proj/.hal/worktrees/wt1".into()
        )),
        Some("/proj/.hal/worktrees/wt1".into())
    );
    // No thread (or thread location missing) falls back to local project.
    assert_eq!(
        Tiling::resolve_picker_folder(None, Some("/proj"), |_| unreachable!()),
        Some("/proj".into())
    );
    assert_eq!(
        Tiling::resolve_picker_folder(Some("t1"), Some("/proj"), |_| None),
        Some("/proj".into())
    );
    // Remote thread or remote project never maps to a local folder.
    assert_eq!(
        Tiling::resolve_picker_folder(Some("remote:srv1:t1"), Some("/proj"), |_| {
            unreachable!("remote thread must not query local checkout")
        }),
        None
    );
    assert_eq!(Tiling::resolve_picker_folder(None, Some("remote:srv1:/srv/p"), |_| None), None);
    assert_eq!(Tiling::resolve_picker_folder(None, None, |_| None), None);
}

#[test]
fn file_search_cache_invalidates_on_files_changed() {
    clear_file_search();
    let mut calls = 0;
    // Cold index initially returns empty and is cached.
    let first = with_files_using(Vec::new(), "main", Some("/repo-cache-test"), |_, _, _| {
        calls += 1;
        Vec::new()
    });
    assert!(first.is_empty());
    assert_eq!(calls, 1);

    // Same query hits the cache before FilesChanged.
    let cached = with_files_using(Vec::new(), "main", Some("/repo-cache-test"), |_, _, _| {
        calls += 1;
        vec!["src/main.rs".into()]
    });
    assert!(cached.is_empty());
    assert_eq!(calls, 1);

    // HostEvent::FilesChanged clears FILE_SEARCH so the next search sees indexed files.
    clear_file_search();
    let fresh = with_files_using(Vec::new(), "main", Some("/repo-cache-test"), |_, _, _| {
        calls += 1;
        vec!["src/main.rs".into()]
    });
    assert_eq!(calls, 2);
    assert_eq!(fresh.len(), 1);
    assert_eq!(fresh[0].entry.reference, "file:/repo-cache-test/src/main.rs");

    // Clearing the query (e.g. closing/reopening picker while unsubscribed from Topic::Files)
    // also invalidates FILE_SEARCH so reopening fetches fresh results.
    let empty = with_files_using(Vec::new(), "   ", Some("/repo-cache-test"), |_, _, _| {
        calls += 1;
        Vec::new()
    });
    assert!(empty.is_empty());
    assert_eq!(calls, 2);
    let reopened = with_files_using(Vec::new(), "main", Some("/repo-cache-test"), |_, _, _| {
        calls += 1;
        vec!["src/lib.rs".into()]
    });
    assert_eq!(calls, 3);
    assert_eq!(reopened[0].entry.reference, "file:/repo-cache-test/src/lib.rs");
    clear_file_search();
}

#[test]
fn has_picker_query_tracks_active_picker_search() {
    let mut t = Tiling::default();
    assert!(!t.has_picker_query());

    t.root.pane_mut(3).unwrap().show = String::new();
    t.query = Some((3, "   ".into()));
    assert!(!t.has_picker_query());

    t.query = Some((3, "lib.rs".into()));
    assert!(t.has_picker_query());

    // Navigating away from the empty pane drops the active picker query.
    t.root.pane_mut(3).unwrap().show = "file:/a/lib.rs".into();
    assert!(!t.has_picker_query());

    // Opening the pane title menu with a query counts too.
    t.menu = Some(3);
    assert!(t.has_picker_query());
}

/// In a workspace on another computer, what its plugins published for its
/// picker replaces this Mac's entries of the same kinds; this Mac's other
/// entries and the host's own items stay. A launcher there is an action.
#[test]
fn a_computers_published_entries_replace_this_macs_of_their_kinds() {
    let mine = |plugin: &str, reference: &str| CatalogItem {
        plugin: plugin.into(),
        ..item(reference, "x")
    };
    let mut catalog = vec![
        item("thread:t1", "A thread"),
        mine("hal.changes", "hal.changes.pane:new"),
        mine("hal.git-history", "hal.git-history:/here/repo"),
        mine("hal.browser", "browser:new"),
    ];
    let theirs = vec![
        mine("hal.changes", "remote:b1:hal.changes.pane:new#ctx={\"project\":\"/p\"}"),
        mine("hal.git-history", "remote:b1:hal.git-history:/there/repo#ctx={\"project\":\"/p\"}"),
    ];
    with_computer_entries(&mut catalog, theirs);
    let shown: Vec<&str> = catalog.iter().map(|i| i.entry.reference.as_str()).collect();
    assert_eq!(
        shown,
        [
            "thread:t1",
            "browser:new",
            "remote:b1:hal.changes.pane:new#ctx={\"project\":\"/p\"}",
            "remote:b1:hal.git-history:/there/repo#ctx={\"project\":\"/p\"}",
        ]
    );
    assert!(is_launcher(shown[2]) && !is_place(shown[2]));
    assert!(!is_launcher(shown[3]));
}
