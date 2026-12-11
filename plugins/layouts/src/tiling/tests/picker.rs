use super::*;
use hal_sdk::remote::devices::{self, ComputerOffer, Device};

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
            Pick::NewChat => "chat",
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
    let rows = picker_items(&catalog, "", &visited(&recent, Some("thread:t3")), scopes::ALL, false);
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
        refs(&picker_items(&catalog, "thread 39", &visited(&recent, None), scopes::ALL, false))[0],
        "thread:t39"
    );
    assert_eq!(
        refs(&picker_items(&catalog, "zsh", &visited(&recent, None), scopes::ALL, false))[..2],
        ["terminal:term-2", "terminal:term-1"]
    );
    assert_eq!(
        refs(&picker_items(&catalog, "new thr", &visited(&recent, None), scopes::ALL, false))[0],
        "new"
    );
    assert!(
        picker_items(&catalog, "composer", &visited(&recent, None), scopes::ALL, false).is_empty()
    );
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
    let rows = picker_items(&catalog, "", &ranking, scopes::ALL, false);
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
    let rows = picker_items(&catalog, "", &ranking, scopes::ALL, false);
    assert_eq!(
        refs(&rows)[..5],
        ["new", "thread:b", "panel:hal.files/files", "thread:a", "thread:c"]
    );
    assert_eq!(rows[1].section, Section::Live);
    // Searching ranks a live thread like a recent one, open or not.
    let live: Vec<String> = vec!["thread:e".into()];
    let ranking = Ranking { recent: &[], active: None, live: &live, open: &open };
    assert_eq!(
        refs(&picker_items(&catalog, "thread", &ranking, scopes::ALL, false))[0],
        "thread:e"
    );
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
    let rows = picker_items(&catalog, "", &visited(&recent, None), scopes::ALL, false);
    assert_eq!(refs(&rows)[..4], ["new", "terminal:new", "about:new", "terminal:term-1"]);
    assert!(rows[..3].iter().all(|r| r.section == Section::Actions));
    assert_eq!(
        refs(&picker_items(&catalog, "web page", &visited(&recent, None), scopes::ALL, false))[0],
        "about:new"
    );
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
    let rows = picker_items(&catalog, "", &visited(&recent, None), scopes::ALL, false);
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
    let mut search = |found: Vec<String>| {
        file_items_using(&[], "main", Some("/repo-cache-test"), &[], |_, _, _| {
            calls += 1;
            found
        })
        .0
    };
    // Cold index initially returns empty and is cached.
    assert!(search(Vec::new()).is_empty());
    // Same query hits the cache before FilesChanged.
    assert!(search(vec!["src/main.rs".into()]).is_empty());
    // HostEvent::FilesChanged clears FILE_SEARCH so the next search sees indexed files.
    clear_file_search();
    let fresh = search(vec!["src/main.rs".into()]);
    assert_eq!(fresh.len(), 1);
    assert_eq!(fresh[0].entry.reference, "file:/repo-cache-test/src/main.rs");
    assert_eq!(
        (fresh[0].entry.title.as_str(), fresh[0].entry.detail.as_deref()),
        ("main.rs", Some("src"))
    );
    assert_eq!(calls, 2);
    clear_file_search();
}

#[test]
fn files_tab_lists_open_and_recent_files_first() {
    clear_file_search();
    let mut viewer = item("file:/elsewhere/notes.md", "notes.md (open)");
    viewer.plugin = "hal.viewer".into();
    let recent = vec!["file:/repo/src/lib.rs".to_owned()];
    let (items, leading) =
        file_items_using(&[viewer], "", Some("/repo"), &recent, |cwd, query, _| {
            assert_eq!((cwd, query), ("/repo", ""));
            vec!["README.md".into(), "src/lib.rs".into()]
        });
    let refs: Vec<&str> = items.iter().map(|i| i.entry.reference.as_str()).collect();
    assert_eq!(refs, ["file:/repo/src/lib.rs", "file:/elsewhere/notes.md", "file:/repo/README.md"]);
    assert_eq!(leading, 2);
    // Each shows its name and its folder in the project, if it's there.
    assert_eq!(
        (items[0].entry.title.as_str(), items[0].entry.detail.as_deref()),
        ("lib.rs", Some("src"))
    );
    assert_eq!(
        (items[1].entry.title.as_str(), items[1].entry.detail.as_deref()),
        ("notes.md", Some("/elsewhere"))
    );
    // A remote folder isn't searched here.
    clear_file_search();
    let (none, _) = file_items_using(&[], "x", Some("remote:a:/srv"), &[], |_, _, _| {
        unreachable!("a remote folder isn't searched")
    });
    assert!(none.is_empty());
    clear_file_search();
}

#[test]
fn all_hides_files_you_were_not_in_and_tabs_narrow_the_list() {
    let mut catalog = vec![
        item("thread:t1", "Fix the build"),
        item("terminal:term-1", "zsh build"),
        item("file:/repo/build.rs", "build.rs"),
        item("file:/repo/old.rs", "old build.rs"),
    ];
    catalog[2].plugin = "hal.viewer".into();
    catalog[3].plugin = "hal.viewer".into();
    let recent = vec!["file:/repo/build.rs".to_owned()];
    let ranking = visited(&recent, None);
    // All: the file you were in, not the other.
    let all = refs(&picker_items(&catalog, "build", &ranking, scopes::ALL, false));
    assert!(all.contains(&"file:/repo/build.rs"));
    assert!(!all.contains(&"file:/repo/old.rs"));
    assert!(
        !refs(&picker_items(&catalog, "", &ranking, scopes::ALL, false))
            .contains(&"file:/repo/old.rs")
    );
    // A tab lists only its kind; New thread only in All and Threads.
    assert_eq!(
        refs(&picker_items(&catalog, "", &ranking, scopes::TERMINALS, false)),
        ["terminal:term-1"]
    );
    let threads = refs(&picker_items(&catalog, "", &ranking, scopes::THREADS, false));
    assert_eq!(threads, ["new", "thread:t1"]);
    assert!(
        !refs(&picker_items(&catalog, "new thr", &ranking, scopes::TERMINALS, false))
            .contains(&"new")
    );
}

#[test]
fn a_chat_with_no_project_is_offered_beside_new_thread_when_asked() {
    let catalog = vec![item("thread:t1", "Fix the build"), item("terminal:term-1", "zsh")];
    let recent = Vec::new();
    let ranking = visited(&recent, None);
    // Below "New thread", in All and Threads only.
    assert_eq!(
        refs(&picker_items(&catalog, "", &ranking, scopes::ALL, true))[..2],
        ["new", "chat"]
    );
    assert_eq!(
        refs(&picker_items(&catalog, "", &ranking, scopes::THREADS, true)),
        ["new", "chat", "thread:t1"]
    );
    assert!(
        !refs(&picker_items(&catalog, "", &ranking, scopes::TERMINALS, true)).contains(&"chat")
    );
    // Not when "New thread" starts one itself.
    assert!(!refs(&picker_items(&catalog, "", &ranking, scopes::ALL, false)).contains(&"chat"));
    // Found by what it's called.
    for query in ["no project", "projectless", "scratch", "new chat"] {
        assert_eq!(refs(&picker_items(&catalog, query, &ranking, scopes::ALL, true))[0], "chat");
    }
    assert!(
        !refs(&picker_items(&catalog, "scratch", &ranking, scopes::ALL, false)).contains(&"chat")
    );
    // "New thread" still wins its own name.
    assert_eq!(refs(&picker_items(&catalog, "new thr", &ranking, scopes::ALL, true))[0], "new");
}

#[test]
fn new_chat_is_offered_only_when_new_thread_goes_in_a_project_here() {
    let project = Project {
        path: "/repo-a".into(),
        name: "repo-a".into(),
        threads: Vec::new(),
        pinned: Vec::new(),
        icon: None,
        icon_picked: false,
    };
    let mut t = Tiling::default();
    t.root.pane_mut(3).unwrap().show = String::new();
    // No project at all: "New thread" starts a chat with no project itself.
    assert!(!t.offers_new_chat(3, &[]));
    // Tagged with a project here: both.
    t.project = Some("/repo-a".into());
    assert!(t.offers_new_chat(3, std::slice::from_ref(&project)));
    // Tagged with another computer's project: only "New thread".
    t.project = Some("remote:srv1:/srv/a".into());
    assert!(!t.offers_new_chat(3, std::slice::from_ref(&project)));
}

#[test]
fn a_pickers_tab_lasts_while_it_is_open() {
    let mut t = Tiling::default();
    t.root.pane_mut(3).unwrap().show = String::new();
    assert_eq!(t.scope_for(3), scopes::ALL);
    t.set_scope(3, scopes::FILES);
    assert_eq!(t.scope_for(3), scopes::FILES);
    assert!(t.searches_files());
    // Only the picker being used has a tab.
    assert_eq!(t.scope_for(4), scopes::ALL);
    // Closing it (Escape, picking something) goes back to All.
    t.query = None;
    assert_eq!(t.scope_for(3), scopes::ALL);
    assert!(!t.searches_files());
    // Another pane's picker starts on All.
    t.set_scope(3, scopes::THREADS);
    t.query = Some((4, String::new()));
    assert_eq!(t.scope_for(4), scopes::ALL);
    assert_eq!(t.scope_for(3), scopes::ALL);
}

#[test]
fn a_typed_tab_goes_back_only_in_its_open_picker() {
    let tabs = scopes::tabs([scopes::FILES]);
    let mut t = Tiling::default();
    t.root.pane_mut(3).unwrap().show = String::new();
    let scope = t.pick_typed.input("f:", || &tabs).unwrap();
    t.set_scope(3, &scope);
    assert!(t.can_go_back(3));
    assert!(!t.can_go_back(4));
    // Closing the picker (Escape, picking something) ends it.
    t.query = None;
    assert!(!t.can_go_back(3));
}

#[test]
fn searches_files_tracks_the_open_pickers_files_tab() {
    let mut t = Tiling::default();
    assert!(!t.searches_files());

    t.root.pane_mut(3).unwrap().show = String::new();
    t.query = Some((3, "lib.rs".into()));
    // Typing in All doesn't search the project's files.
    assert!(!t.searches_files());

    t.set_scope(3, scopes::FILES);
    assert!(t.searches_files());

    // Navigating away from the empty pane closes its picker.
    t.root.pane_mut(3).unwrap().show = "file:/a/lib.rs".into();
    assert!(!t.searches_files());

    // Opening the pane title menu counts too.
    t.menu = Some(3);
    assert!(t.searches_files());
}

/// Another computer's launcher is an action in its picker, not a place;
/// what else it published is a place.
#[test]
fn a_computers_launcher_is_an_action() {
    let launcher = "remote:b1:hal.changes.pane:new#ctx={\"project\":\"/p\"}";
    let history = "remote:b1:hal.git-history:/there/repo#ctx={\"project\":\"/p\"}";
    assert!(is_launcher(launcher) && !is_place(launcher));
    assert!(!is_launcher(history));
}

/// Marks come from the workspace's explicit tag: its own computer's
/// references go unmarked, this device's get its mark (but the sidebar and
/// an empty pane), a third computer's keep theirs. Untagged (an untagged
/// workspace focused on a thread on B, or no layout snapshot), nothing local
/// is marked and B keeps its mark.
#[test]
fn marks_follow_the_workspaces_tagged_computer() {
    use super::render::{Mark, mark_of};
    const B: &str = "0123456789abcdef";
    const C: &str = "fedcba9876543210";
    let on_b = format!("thread:remote:{B}:2b1c");
    let b_panel = format!("remote:{B}:panel:hal.files/files");
    let on_c = format!("remote:{C}:panel:hal.changes/pane");
    assert_eq!(mark_of(&on_b, Some(B)), Mark::None);
    assert_eq!(mark_of(&b_panel, Some(B)), Mark::None);
    assert_eq!(mark_of(&on_c, Some(B)), Mark::Computer(C));
    assert_eq!(mark_of("thread:l1", Some(B)), Mark::ThisDevice);
    assert_eq!(mark_of("browser:new", Some(B)), Mark::ThisDevice);
    assert_eq!(mark_of(SIDEBAR, Some(B)), Mark::None);
    assert_eq!(mark_of("", Some(B)), Mark::None);
    // No own computer (untagged, forgotten, or before the layout said).
    assert_eq!(mark_of(&on_b, None), Mark::Computer(B));
    assert_eq!(mark_of("thread:l1", None), Mark::None);
}

#[test]
fn a_computers_chip_lists_its_threads_its_projects_first() {
    const APP: &str = "remote:0123456789abcdef:/Users/me/app";
    let thread = |id: &str, project: &str, updated_at: u64, status| hal_sdk::host::RemoteThread {
        summary: ThreadSummary {
            id: id.into(),
            title: Some(format!("Title {id}")),
            cwd: project.into(),
            status,
            updated_at,
            needs_input: false,
            pending_question: false,
            plugin_source: None,
            parent: None,
            background: false,
        },
        server: "0123456789abcdef".into(),
        project: project.into(),
        path: "/Users/me/app".into(),
        branch: None,
        worktree_status: None,
        unseen: false,
    };
    let share = hal_sdk::host::RemoteShare {
        synced: true,
        projects: vec![hal_sdk::host::RemoteProject {
            id: APP.into(),
            path: "/Users/me/app".into(),
            name: "app".into(),
            threads: vec![],
            git: None,
        }],
        threads: vec![
            thread("remote:0123456789abcdef:old", APP, 10, ThreadStatus::Idle),
            thread(
                "remote:0123456789abcdef:other",
                "remote:0123456789abcdef:/srv/x",
                50,
                ThreadStatus::Idle,
            ),
            thread("remote:0123456789abcdef:new", APP, 20, ThreadStatus::Running),
        ],
    };
    let catalog =
        vec![item("thread:local", "Local"), item("thread:remote:0123456789abcdef:old", "Seen")];
    // Statuses come from the host's activity, by id; a thread it doesn't
    // know (its computer not fresh) has none and isn't busy.
    let state = |kind, label: &str, running| host::ThreadState {
        status: Some(EntryStatus { kind, label: label.into() }),
        running,
        waiting: None,
        idle_unseen: false,
        subthreads_working: 0,
        subthreads_waiting: None,
    };
    let activity = HashMap::from([
        (
            "remote:0123456789abcdef:old".to_owned(),
            state(StatusKind::SubthreadsWorking, "1 subthread working", false),
        ),
        ("remote:0123456789abcdef:new".to_owned(), state(StatusKind::Working, "Working", true)),
    ]);
    let theirs = remote_thread_items(&share, Some(APP), &activity);
    let old = theirs.iter().find(|i| i.entry.reference.ends_with(":old")).unwrap();
    assert_eq!(
        old.entry.status.as_ref().map(|s| (s.kind, s.label.as_str())),
        Some((StatusKind::SubthreadsWorking, "1 subthread working"))
    );
    let other = theirs.iter().find(|i| i.entry.reference.ends_with(":other")).unwrap();
    assert!(other.entry.status.is_none() && !other.entry.busy);
    // Statuses don't move a thread: the order is the same without them.
    let order = |items: &[CatalogItem]| -> Vec<String> {
        items.iter().map(|i| i.entry.reference.clone()).collect()
    };
    assert_eq!(order(&theirs), order(&remote_thread_items(&share, Some(APP), &HashMap::new())));
    let offer = |panels| ComputerOffer {
        server: "0123456789abcdef".into(),
        threads: theirs.clone(),
        panels,
        entries: Vec::new(),
    };
    // On that computer's chip: its threads, the workspace's project's first
    // (newest first), then the rest; one the catalog lists already isn't
    // listed twice; this Mac's are left out.
    let on_it = Device::Computer("0123456789abcdef".into());
    let listed = devices::device_catalog(catalog.clone(), &on_it, vec![offer(Ok(Vec::new()))]);
    let refs: Vec<&str> = listed.iter().map(|i| i.entry.reference.as_str()).collect();
    assert_eq!(
        refs,
        [
            "thread:remote:0123456789abcdef:new",
            "thread:remote:0123456789abcdef:other",
            "thread:remote:0123456789abcdef:old"
        ]
    );
    let new = &listed[0].entry;
    assert_eq!(new.detail.as_deref(), Some("app"));
    assert!(new.busy);
    assert_eq!(new.status.as_ref().map(|s| s.kind), Some(StatusKind::Working));
    assert_eq!(listed[1].entry.detail.as_deref(), Some("x"));
    // On This Mac's: only this Mac's.
    let listed = devices::device_catalog(catalog.clone(), &Device::ThisMac, vec![]);
    assert_eq!(
        listed.iter().map(|i| i.entry.reference.as_str()).collect::<Vec<_>>(),
        ["thread:local"]
    );
    // On All: theirs first, then this Mac's.
    let listed = devices::device_catalog(catalog, &Device::All, vec![offer(Ok(Vec::new()))]);
    assert_eq!(
        listed.iter().map(|i| i.entry.reference.as_str()).collect::<Vec<_>>(),
        [
            "thread:remote:0123456789abcdef:new",
            "thread:remote:0123456789abcdef:other",
            "thread:local",
            "thread:remote:0123456789abcdef:old"
        ]
    );
}

#[test]
fn a_device_chip_lasts_while_its_picker_is_open() {
    const MAC_BOOK: &str = "0123456789abcdef";
    let mut t = Tiling::default();
    t.root.pane_mut(3).unwrap().show = String::new();
    // Nothing picked: the workspace's device (asked of the host).
    assert_eq!(t.picked_device(3), None);
    t.query = Some((3, "notes".into()));
    t.set_device(3, Device::Computer(MAC_BOOK.into()));
    assert_eq!(t.picked_device(3), Some(&Device::Computer(MAC_BOOK.into())));
    // What's typed stays.
    assert_eq!(t.query_for(3), "notes");
    // Another pane's picker, or this one closed: back to the workspace's.
    assert_eq!(t.picked_device(4), None);
    t.query = None;
    assert_eq!(t.picked_device(3), None);
}

#[test]
fn new_thread_goes_to_the_chip_picked() {
    const MAC_BOOK: &str = "0123456789abcdef";
    const APP: &str = "remote:0123456789abcdef:/Users/me/app";
    const SITE: &str = "remote:0123456789abcdef:/Users/me/site";
    let on_it = || Device::Computer(MAC_BOOK.into());
    let mut t = Tiling::default();
    t.root.pane_mut(3).unwrap().show = String::new();
    t.project = Some(APP.into());
    t.query = Some((3, String::new()));
    // The workspace's own chip, or none picked: where it always went.
    assert_eq!(t.chip_new_thread(3, on_it, |_| unreachable!()), None);
    t.set_device(3, on_it());
    assert_eq!(t.chip_new_thread(3, on_it, |_| unreachable!()), None);
    t.set_device(3, Device::All);
    assert_eq!(t.chip_new_thread(3, on_it, |_| unreachable!()), None);
    // This Mac's, in a workspace about another computer's project: a chat
    // with no project, and no "New chat without a project" beside it.
    t.set_device(3, Device::ThisMac);
    assert_eq!(
        t.chip_new_thread(3, on_it, |_| unreachable!()),
        Some(crate::tiling::open::NewThreadTarget::Projectless)
    );
    // This Mac's in a workspace about a project here: that project.
    t.project = Some("/Users/me/notes".into());
    assert_eq!(
        t.chip_new_thread(3, || Device::Computer("fedcba9876543210".into()), |_| unreachable!()),
        Some(crate::tiling::open::NewThreadTarget::Project("/Users/me/notes".into()))
    );
    // A computer's, from a workspace here: the project it picks there, or
    // none (it hasn't shared one).
    t.set_device(3, on_it());
    assert_eq!(
        t.chip_new_thread(3, || Device::ThisMac, |s| Some(format!("remote:{s}:/Users/me/site"))),
        Some(crate::tiling::open::NewThreadTarget::Project(SITE.into()))
    );
    assert_eq!(
        t.chip_new_thread(3, || Device::ThisMac, |_| None),
        Some(crate::tiling::open::NewThreadTarget::None)
    );
}
