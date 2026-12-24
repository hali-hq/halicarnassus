use super::*;

fn thread(id: &str, at: u64, parent: Option<&str>) -> ThreadSummary {
    ThreadSummary {
        id: id.into(),
        title: Some(format!("Title {id}")),
        cwd: "/p".into(),
        status: ThreadStatus::Idle,
        updated_at: at,
        needs_input: false,
        pending_question: false,
        plugin_source: None,
        parent: parent.map(|p| ThreadParent::Thread(p.into())),
        background: false,
    }
}

fn archived(id: &str, at: u64, project: &str, parent: Option<&str>) -> ArchivedThread {
    ArchivedThread {
        id: id.into(),
        title: Some(format!("Title {id}")),
        project: project.into(),
        project_name: project.rsplit('/').next().unwrap_or_default().into(),
        preview: format!("Preview {id}"),
        parent: parent.map(|p| ThreadParent::Thread(p.into())),
        updated_at: at,
        archived_at: at,
    }
}

fn listed<'a>(live: &'a [ThreadSummary], groups: &[&'a str]) -> Listed<'a> {
    Listed {
        threads: live.iter().map(|t| (t.id.as_str(), (t.cwd.as_str(), t))).collect(),
        groups: groups.iter().copied().collect(),
        scoped: false,
    }
}

fn words(query: &str) -> Vec<String> {
    query.split_whitespace().map(str::to_lowercase).collect()
}

/// Each home's families, by id.
fn homes(list: &List<'_>) -> BTreeMap<String, Vec<Vec<String>>> {
    let threads = &list.archive.unwrap().threads;
    let ids = |f: &Vec<usize>| f.iter().map(|ix| threads[*ix].summary.id.clone()).collect();
    let families =
        |bunches: &Vec<Cow<'_, Bunch>>| bunches.iter().flat_map(|b| &b.families).map(ids).collect();
    list.homes.iter().map(|(home, b)| ((*home).to_owned(), families(b))).collect()
}

fn homes_of(archive: &Archive, listed: &Listed<'_>, query: &str) -> Vec<(String, String)> {
    homes(&List::new(archive, listed, &words(query), &HashMap::new()))
        .into_iter()
        .map(|(home, families)| {
            let families: Vec<String> = families.iter().map(|f| f.join(" ")).collect();
            (home, families.join(", "))
        })
        .collect()
}

fn pairs(want: &[(&str, &str)]) -> Vec<(String, String)> {
    want.iter().map(|(a, b)| ((*a).to_owned(), (*b).to_owned())).collect()
}

#[test]
fn an_archived_thread_goes_under_the_one_that_started_it() {
    let live = [thread("live", 9, None)];
    let mut plugins = archived("by-plugin", 1, "/a", None);
    plugins.parent = Some(ThreadParent::Plugin("tasks".into()));
    let archive = Archive::new(vec![
        // Listed before the one it's under, as the latest archived.
        archived("kid", 1, "/b", Some("top")),
        archived("top", 1, "/a", None),
        archived("grandkid", 1, "/a", Some("kid")),
        // Under a live thread of another project, with one under it.
        archived("worker", 1, "/b", Some("live")),
        archived("helper", 1, "/b", Some("worker")),
        archived("orphan", 1, "/b", Some("gone")),
        plugins,
        archived("chat", 1, "", None),
    ]);
    assert_eq!(
        homes_of(&archive, &listed(&live, &["/a", "/b", NO_PROJECT]), ""),
        pairs(&[
            ("/a", "top kid grandkid, by-plugin"),
            ("/b", "orphan"),
            ("live", "worker helper"),
            (NO_PROJECT, "chat"),
        ])
    );
}

#[test]
fn a_restored_parent_keeps_its_archived_subthreads_under_it() {
    let kid = || archived("kid", 1, "/a", Some("top"));
    let before = Archive::new(vec![archived("top", 1, "/a", None), kid()]);
    assert_eq!(homes_of(&before, &listed(&[], &["/a"]), ""), pairs(&[("/a", "top kid")]));
    let after = Archive::new(vec![kid()]);
    let live = [thread("top", 2, None)];
    assert_eq!(homes_of(&after, &listed(&live, &["/a"]), ""), pairs(&[("top", "kid")]));
    // Deleted for good instead: the subthread stands on its own.
    assert_eq!(homes_of(&after, &listed(&[], &["/a"]), ""), pairs(&[("/a", "kid")]));
}

#[test]
fn archived_threads_in_a_cycle_all_show() {
    let archive = Archive::new(vec![
        archived("x", 1, "/a", Some("y")),
        archived("y", 1, "/a", Some("x")),
        archived("under", 1, "/a", Some("x")),
        archived("self", 1, "/a", Some("self")),
    ]);
    let listed = listed(&[], &["/a"]);
    let list = List::new(&archive, &listed, &[], &HashMap::new());
    assert_eq!(list.threads_in("/a"), 4);
    let sidebar = Sidebar { archived_open: vec!["/a".into()], ..Sidebar::default() };
    assert_eq!(shown(&sidebar, &list, "/a").len(), 1 + 4);
    // Searching climbs to what's above: it ends there too.
    let found = List::new(&archive, &listed, &words("under"), &HashMap::new());
    assert!(found.has("/a"));
}

#[test]
fn a_project_out_of_the_list_goes_last_and_a_scoped_list_leaves_it_out() {
    let live = [thread("live", 1, None)];
    let archive = Archive::new(vec![
        archived("here", 1, "/a", None),
        archived("removed", 1, "/gone", None),
        archived("elsewhere", 1, "/b", Some("live")),
        archived("mine", 1, "/a", Some("other-live")),
    ]);
    let all = listed(&live, &["/a"]);
    assert_eq!(
        homes_of(&archive, &all, ""),
        pairs(&[("/a", "here, mine"), ("live", "elsewhere"), (OTHERS, "removed")])
    );
    // Narrowed to /a: its own, one started from a project not shown too.
    let scoped = Listed { scoped: true, ..listed(&[], &["/a"]) };
    assert_eq!(homes_of(&archive, &scoped, ""), pairs(&[("/a", "here, mine")]));
}

#[test]
fn a_scoped_list_has_its_threads_from_a_conversation_archived_elsewhere() {
    let archive = Archive::new(vec![
        archived("coordinator", 9, "/b", None),
        archived("worker", 1, "/a", Some("coordinator")),
        archived("helper", 1, "/a", Some("worker")),
        archived("between", 1, "/b", Some("coordinator")),
        archived("second", 1, "/a", Some("between")),
        archived("not-here", 1, "/b", Some("worker")),
    ]);
    let groups = ["/a", "/b"];
    assert_eq!(homes_of(&archive, &listed(&[], &groups), "").len(), 1, "one conversation in /b");
    let scoped = Listed { scoped: true, ..listed(&[], &groups[..1]) };
    assert_eq!(homes_of(&archive, &scoped, ""), pairs(&[("/a", "worker helper, second")]));
    // What the row says, and what it unfolds.
    let list = List::new(&archive, &scoped, &[], &HashMap::new());
    let sidebar = Sidebar { archived_open: vec!["/a".into()], ..Sidebar::default() };
    let block = sidebar.archived_block(&list, "/a", "/a", 0, None, 100);
    assert!(format!("{:?}", block.rows).contains("2 archived"));
    assert_eq!(
        shown(&sidebar, &list, "/a"),
        ["archived-in-/a", "archived-worker", "archived-second"]
    );
    assert_eq!(homes_of(&archive, &scoped, "helper"), pairs(&[("/a", "worker helper")]));
    assert!(homes_of(&archive, &scoped, "coordinator").is_empty());
}

#[test]
fn a_paired_computers_go_in_its_own_groups() {
    let server = "remote:0123456789abcdef";
    let (app, chat) = (format!("{server}:t1"), format!("{server}:t2"));
    let project = format!("{server}:/srv/app");
    let none = format!("{server}:{}", hal_sdk::remote::NO_PROJECT_PATH);
    let archive = Archive::new(vec![
        archived(&app, 1, &project, None),
        archived(&chat, 1, "", None),
        // The same folder on this computer.
        archived("local", 1, "/srv/app", None),
    ]);
    let groups = [project.as_str(), &none, "/srv/app"];
    let list = List::new(&archive, &listed(&[], &groups), &[], &HashMap::new());
    let homes = homes(&list);
    assert_eq!(homes[&project], [[app]]);
    assert_eq!(homes[&none], [[chat]]);
    assert_eq!(homes["/srv/app"], [["local"]]);
    // Its computer's name counts in a search, with a word of the thread's.
    let computers = HashMap::from([("0123456789abcdef", "build box".to_owned())]);
    let search = |query: &str| {
        let list = List::new(&archive, &listed(&[], &groups), &words(query), &computers);
        list.homes.values().flatten().map(|b| b.threads().count()).sum::<usize>()
    };
    assert_eq!(search("build t1"), 1);
    assert_eq!(search("studio t1"), 0);
    assert_eq!(search("build box"), 0, "a name alone lists nothing");
}

#[test]
fn a_search_finds_a_nested_thread_with_those_above_it() {
    let live = [thread("root", 9, None), thread("live", 9, Some("root")), thread("no", 9, None)];
    let archive = Archive::new(vec![
        archived("top", 1, "/a", None),
        archived("kid", 1, "/a", Some("top")),
        archived("needle", 1, "/a", Some("kid")),
        archived("sibling", 1, "/a", Some("top")),
        archived("needle2", 1, "/a", Some("live")),
        archived("unrelated", 1, "/a", None),
    ]);
    let has_room = listed(&live, &["/a"]);
    let list = List::new(&archive, &has_room, &words("NEEDLE title"), &HashMap::new());
    assert_eq!(homes(&list)["/a"], [["top", "kid", "needle"]]);
    assert_eq!(homes(&list)["live"], [["needle2"]]);
    // The live threads it's under stay in the list, and no others.
    let mut above: Vec<&str> = list.above.iter().copied().collect();
    above.sort_unstable();
    assert_eq!(above, ["live", "root"]);
    // The first message counts, and the project's name beside it.
    assert_eq!(homes_of(&archive, &has_room, "preview unrelated a").len(), 1);
    assert!(homes_of(&archive, &has_room, "needle nowhere").is_empty());
}

#[test]
fn a_search_shows_no_live_thread_of_another_project_above_a_match() {
    let mut live =
        [thread("root", 9, None), thread("mid", 9, Some("root")), thread("low", 9, Some("mid"))];
    live[0].cwd = "/other".into();
    let archive = Archive::new(vec![archived("needle", 1, "/a", Some("low"))]);
    let listed = listed(&live, &["/p", "/other"]);
    let list = List::new(&archive, &listed, &words("needle"), &HashMap::new());
    assert!(list.has("low"));
    // Nested in the list only under those of its own project.
    assert_eq!(list.above, HashSet::from(["low", "mid"]));
}

/// The ids of the rows `home`'s block shows to the keyboard.
fn shown(sidebar: &Sidebar, list: &List<'_>, home: &str) -> Vec<String> {
    let block = sidebar.archived_block(list, home, home, 0, None, 100);
    block.entries.iter().map(Entry::node_id).collect()
}

#[test]
fn an_archived_row_unfolds_its_threads_newest_first_up_to_the_limit() {
    let mut threads: Vec<_> = (0..5).map(|n| archived(&format!("t{n}"), n, "/a", None)).collect();
    // Lifts t0, but only once it's unfolded does it show.
    threads.push(archived("kid", 50, "/a", Some("t0")));
    let archive = Archive::new(threads);
    let listed = listed(&[], &["/a"]);
    let list = List::new(&archive, &listed, &[], &HashMap::new());
    let mut sidebar = Sidebar { limit: Some(2), ..Sidebar::default() };
    // Folded: only the row, which counts conversations, not threads.
    assert_eq!(shown(&sidebar, &list, "/a"), ["archived-in-/a"]);
    let block = sidebar.archived_block(&list, "/a", "/a", 0, None, 100);
    assert!(format!("{:?}", block.rows).contains("5 archived"));

    sidebar.archived_open.push("/a".into());
    let more = "more-archived:/a";
    assert_eq!(
        shown(&sidebar, &list, "/a"),
        ["archived-in-/a", "archived-t0", "archived-t4", more]
    );
    let block = sidebar.archived_block(&list, "/a", "/a", 0, None, 100);
    assert_eq!(block.folds, [("t0".to_owned(), true)]);
    assert!(format!("{:?}", block.rows).contains("Show 3 more"));

    sidebar.unfolded.push("t0".into());
    sidebar.expanded.push("archived:/a".into());
    assert_eq!(
        shown(&sidebar, &list, "/a"),
        ["archived-in-/a", "archived-t0", "archived-kid", "archived-t4", "archived-t3"]
            .into_iter()
            .chain(["archived-t2", "archived-t1", more])
            .collect::<Vec<_>>()
    );
    // Nothing archived there: no row.
    assert!(shown(&sidebar, &list, "/b").is_empty());
}

#[test]
fn a_search_shows_its_matches_under_a_label_up_to_the_limit() {
    let archive =
        Archive::new((0..5).map(|n| archived(&format!("t{n}"), n, "/gone", None)).collect());
    let listed = listed(&[], &["/a"]);
    let sidebar = Sidebar { limit: Some(2), ..Sidebar::default() };
    let list = List::new(&archive, &listed, &words("title"), &HashMap::new());
    let more = "more-archived:other-projects";
    assert_eq!(shown(&sidebar, &list, OTHERS), ["archived-t4", "archived-t3", more]);
    let block = sidebar.archived_block(&list, OTHERS, OTHERS, 0, None, 100);
    let drawn = format!("{:?}", block.rows);
    assert!(drawn.contains("Archived in other projects"), "{drawn}");
    // Each names the project it isn't under.
    assert!(drawn.contains("gone"), "{drawn}");
}

#[test]
fn only_the_archive_channel_drops_what_was_read() {
    let mut sidebar = Sidebar { archive: Some(Rc::default()), ..Sidebar::default() };
    let status =
        ThreadStatusEvent { thread: "t".into(), status: ThreadStatus::Running, needs_input: false };
    sidebar.on_host_event(HostEvent::ThreadStatusChanged(status));
    sidebar.on_host_event(HostEvent::ThreadCreated("t".into()));
    sidebar.on_host_event(HostEvent::ChannelChanged("hal.allowance/v1".into()));
    assert!(sidebar.archive.is_some());
    sidebar.on_host_event(HostEvent::ChannelChanged(ARCHIVE_CHANNEL.into()));
    assert!(sidebar.archive.is_none());
}

#[test]
fn a_thread_restored_while_its_delete_question_shows_is_not_deleted() {
    let list = || vec![archived("asked", 1, "/a", None), archived("other", 1, "/a", None)];
    let asking = || Sidebar {
        archive: Some(Rc::new(Archive::new(list()))),
        confirm_delete: Some("asked".into()),
        ..Sidebar::default()
    };
    let mut sidebar = asking();
    assert!(sidebar.confirmed_delete("asked", list));
    assert!(sidebar.confirm_delete.is_none());
    // Restored elsewhere, and the sidebar hasn't heard yet: it's a live thread.
    let mut sidebar = asking();
    assert!(!sidebar.confirmed_delete("asked", || list().split_off(1)));
    assert!(sidebar.confirm_delete.is_none());
    assert!(sidebar.archive.unwrap().get("asked").is_none());
}

#[test]
fn a_fold_counts_what_is_archived_under_it() {
    let all = [
        thread("top", 9, None),
        thread("kid", 8, Some("top")),
        thread("late", 7, Some("top")),
        thread("alone", 1, None),
    ];
    let rows: Vec<&ThreadSummary> = all.iter().collect();
    let archived = |id: &str| match id {
        "top" => 3,
        "kid" => 2,
        "alone" => 1,
        _ => 0,
    };
    let run = |folded: &[&str], keep: &str| {
        let folded = |id: &str| folded.contains(&id);
        let rows = fold(nest(&rows, &[]).0, 0, folded, |t| t.id == keep, archived).0;
        let counts: Vec<_> =
            rows.iter().map(|r| (r.thread.id.clone(), r.subthreads, r.hidden)).collect();
        let lines: Vec<String> = lines(rows)
            .into_iter()
            .map(|l| match l {
                Line::Thread(row) => format!("{} {}", row.depth, row.thread.id),
                Line::Archived { under, depth } => format!("{depth} archived of {under}"),
            })
            .collect();
        (counts, lines)
    };
    let row = |id: &str, subs, hidden| (id.to_owned(), subs, hidden);
    // Unfolded: after everything live under each.
    let (counts, lines) = run(&[], "");
    assert_eq!(counts[0], row("top", 7, 0));
    assert_eq!(
        lines,
        [
            "0 top",
            "1 kid",
            "2 archived of kid",
            "1 late",
            "1 archived of top",
            "0 alone",
            "1 archived of alone"
        ]
    );
    // Folded: all counted, one with only archived ones too.
    let (counts, lines) = run(&["top", "alone"], "");
    assert_eq!(counts, [row("top", 7, 7), row("alone", 1, 1)]);
    assert_eq!(lines, ["0 top", "0 alone"]);
    // Folded further down: that thread's to show.
    assert_eq!(run(&["kid"], "").0[..2], [row("top", 7, 0), row("kid", 2, 2)]);
    // One kept in sight keeps nothing archived there with it.
    let (counts, lines) = run(&["top"], "kid");
    assert_eq!(counts[..2], [row("top", 7, 6), row("kid", 2, 2)]);
    assert_eq!(lines[..3], ["0 top", "1 kid", "0 alone"]);
}

#[test]
fn folds_are_kept_for_archived_threads() {
    let live = [thread("live", 1, None)];
    let archive = Archive::new(vec![
        archived("worker", 1, "/a", Some("live")),
        archived("top", 1, "/a", None),
    ]);
    let known: HashMap<&str, &ThreadSummary> = live
        .iter()
        .chain(archive.threads.iter().map(|a| &a.summary))
        .map(|t| (t.id.as_str(), t))
        .collect();
    let mut unfolded = vec!["top".to_owned(), "deleted".to_owned()];
    // With the live thread it's under; one that's gone is dropped.
    refold(&mut unfolded, "worker", false, &known, &[]);
    assert_eq!(unfolded, ["top", "worker", "live"]);
    refold(&mut unfolded, "live", true, &known, &[]);
    assert_eq!(unfolded, ["top", "worker"]);
}

#[test]
fn the_keyboard_finds_the_group_of_an_archived_row() {
    let entries = [
        (Entry::Project("/a".into()), 0),
        (Entry::Archived("/a".into()), 0),
        (Entry::ArchivedThread("t".into()), 0),
        (Entry::Archived(OTHERS.into()), 1),
        (Entry::ArchivedThread("u".into()), 1),
    ];
    assert_eq!(rows_above(&entries, 2).last(), Some(&&Entry::Project("/a".into())));
    // Not the project above, which it isn't in.
    let others = [&Entry::ArchivedThread("u".into()), &Entry::Archived(OTHERS.into())];
    assert_eq!(rows_above(&entries, 4), others);
    // ↓ from the search field: an archived match when there's no other.
    assert_eq!(first_focus_entry(&entries), Some(&Entry::ArchivedThread("t".into())));
}

#[test]
fn the_hints_name_the_fold_of_an_archived_thread_that_has_one() {
    let mut sidebar =
        Sidebar { cursor: Some(Entry::ArchivedThread("t".into())), ..Sidebar::default() };
    assert!(!format!("{:?}", sidebar.key_hints()).contains(" fold"));
    sidebar.thread_folds.push(("t".into(), true));
    assert!(format!("{:?}", sidebar.key_hints()).contains(" fold"));
}

#[test]
fn an_archived_chat_with_no_project_says_so() {
    assert_eq!(archived_place(""), "No project");
    assert_eq!(archived_place("/Users/me/app"), "/Users/me/app");
    // Another computer's: its folder there, not the qualified id.
    assert_eq!(archived_place("remote:0123456789abcdef:/srv/app"), "/srv/app");
}
