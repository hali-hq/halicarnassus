use super::*;

pub(crate) const A: &str = "0123456789abcdef";
pub(crate) const B: &str = "fedcba9876543210";

pub(crate) fn info(id: &str, state: ServerState) -> ServerInfo {
    ServerInfo {
        id: id.into(),
        name: format!("server {id}"),
        initials: None,
        state,
        device_id: None,
    }
}

pub(crate) fn project(path: &str, threads: &[&str]) -> proto::Project {
    proto::Project {
        path: path.into(),
        name: path.rsplit('/').next().unwrap_or(path).into(),
        icon: None,
        threads: threads.iter().map(|t| (*t).to_owned()).collect(),
        git: Some(true),
        projectless: false,
        orchestrate: None,
    }
}

pub(crate) fn summary(id: &str, project: &str) -> proto::ThreadSummary {
    proto::ThreadSummary {
        id: id.into(),
        title: Some(format!("Thread {id}")),
        project: project.into(),
        cwd: project.into(),
        branch: None,
        worktree_status: None,
        status: proto::ThreadStatus::Idle,
        turn_started_at: None,
        needs_input: false,
        pending_question: false,
        bg_agents: 0,
        bg_commands: 0,
        unseen: false,
        asked: None,
        status_line: None,
        updated_at: 1,
        parent: None,
        reports_to: None,
        model: None,
        model_id: None,
        model_name: None,
        effort: None,
        effort_levels: Vec::new(),
        provider: None,
        started: false,
        account: None,
        provider_account: None,
        mode: None,
        context: None,
        outbox: Vec::new(),
        secret_requests: Vec::new(),
        archived_at: None,
        archive_gen: None,
        cache_expires_at: None,
        cache_ttl: None,
        env: Default::default(),
        background: false,
    }
}

pub(crate) fn notice(id: u64, ix: u64, text: &str) -> proto::Item {
    proto::Item {
        id,
        ix,
        at: None,
        kind: proto::ItemKind::Notice {
            text: text.into(),
            error: false,
            divider: false,
            folder_gone: None,
        },
        meta: None,
    }
}

pub(crate) fn patch(thread: &str, reset: bool, items: Vec<proto::Item>, len: u64) -> RawPatch {
    RawPatch {
        thread: thread.into(),
        reset,
        earlier: 0,
        len,
        items: items.into_iter().map(Arc::new).collect(),
        loaded: true,
        loading_earlier: false,
        error: None,
        waiting_for_visit: false,
    }
}

/// What a connected server sends first: its connection, then its projects.
pub(crate) fn synced(projects: Vec<proto::Project>, threads: Vec<proto::ThreadSummary>) -> Changes {
    Changes {
        connection: Some(Connection::Connected { host_name: "h".into(), host_version: "1".into() }),
        projects: Some(projects),
        threads,
        ..Changes::default()
    }
}

fn r<'a>(server: &'a str, id: &'a str) -> Remote<'a> {
    Remote { server, id }
}

fn shown(list: &[(&str, &str, u32)]) -> BTreeMap<(String, String), u32> {
    list.iter().map(|(s, t, n)| (((*s).to_owned(), (*t).to_owned()), *n)).collect()
}

fn texts(held: &Held) -> Vec<String> {
    held.items
        .iter()
        .map(|item| match &item.kind {
            proto::ItemKind::Notice { text, .. } => text.clone(),
            _ => String::new(),
        })
        .collect()
}

#[test]
fn a_cold_restore_waits_for_the_first_list() {
    // At launch: the server is known (Settings) but hasn't answered.
    let mut mirror = Mirror::default();
    mirror.set_servers(vec![info(A, ServerState::Connecting)]);
    assert_eq!(mirror.presence(r(A, "t1")), Presence::PendingSync);
    // Connected, but its list isn't here yet.
    mirror.set_servers(vec![info(A, ServerState::Connected)]);
    let connected = Changes {
        connection: Some(Connection::Connected { host_name: "h".into(), host_version: "1".into() }),
        ..Changes::default()
    };
    mirror.apply(A, connected);
    assert_eq!(mirror.presence(r(A, "t1")), Presence::PendingSync);
    // Its list: t1 is there, t2 isn't.
    let applied = mirror.apply(A, synced(vec![project("/p", &["t1"])], Vec::new()));
    assert!(applied.list);
    assert_eq!(mirror.presence(r(A, "t1")), Presence::Present);
    assert_eq!(mirror.presence(r(A, "t2")), Presence::Removed);
    // A server nobody paired.
    assert_eq!(mirror.presence(r(B, "t1")), Presence::Forgotten);
}

#[test]
fn offline_keeps_what_it_had_and_confirms_nothing() {
    let mut mirror = Mirror::default();
    mirror.set_servers(vec![info(A, ServerState::Connected)]);
    mirror.apply(A, synced(vec![project("/p", &["t1"])], vec![summary("t1", "/p")]));
    mirror.set_servers(vec![info(A, ServerState::Offline)]);
    assert_eq!(mirror.presence(r(A, "t1")), Presence::Offline);
    assert_eq!(mirror.presence(r(A, "gone")), Presence::Offline, "unknown till it's back");
    assert!(mirror.summary(r(A, "t1")).is_some(), "the last list stays");
    // Back: until the new list comes, nothing is confirmed.
    mirror.set_servers(vec![info(A, ServerState::Connected)]);
    assert_eq!(mirror.presence(r(A, "gone")), Presence::PendingSync);
    // The new list (t1 deleted while offline).
    mirror.apply(A, synced(vec![project("/p", &[])], Vec::new()));
    assert_eq!(mirror.presence(r(A, "t1")), Presence::Present, "its summary is still held");
    let removed = Changes { removed_threads: vec!["t1".into()], ..Changes::default() };
    mirror.apply(A, removed);
    assert_eq!(mirror.presence(r(A, "t1")), Presence::Removed);
}

#[test]
fn an_empty_project_is_listed() {
    let mut mirror = Mirror::default();
    mirror.set_servers(vec![info(A, ServerState::Connected)]);
    mirror.apply(A, synced(vec![project("/empty", &[]), project("/p", &["t1"])], Vec::new()));
    let server = mirror.server(A).unwrap();
    assert!(server.synced);
    assert_eq!(server.projects.len(), 2);
    assert!(server.projects[0].threads.is_empty());
}

#[test]
fn two_servers_with_the_same_ids_and_paths_stay_apart() {
    let mut mirror = Mirror::default();
    mirror.set_servers(vec![info(A, ServerState::Connected), info(B, ServerState::Connected)]);
    let mut a = summary("t1", "/p");
    a.title = Some("on A".into());
    let mut b = summary("t1", "/p");
    b.title = Some("on B".into());
    mirror.apply(A, synced(vec![project("/p", &["t1"])], vec![a]));
    mirror.apply(B, synced(vec![project("/p", &["t1"])], vec![b]));
    assert_eq!(mirror.summary(r(A, "t1")).unwrap().title.as_deref(), Some("on A"));
    assert_eq!(mirror.summary(r(B, "t1")).unwrap().title.as_deref(), Some("on B"));

    // Shown on both: two subscriptions, two transcripts.
    let subs = mirror.set_consumers(&shown(&[(A, "t1", 1), (B, "t1", 1)]));
    assert_eq!(subs.len(), 2);
    let on_a = Changes {
        transcripts: vec![patch("t1", true, vec![notice(1, 0, "from A")], 1)],
        ..Changes::default()
    };
    let applied = mirror.apply(A, on_a);
    assert_eq!(applied.items, vec![(qualify(A, "t1"), 1)]);
    assert_eq!(texts(mirror.transcript(r(A, "t1")).unwrap()), ["from A"]);
    assert_eq!(mirror.transcript(r(B, "t1")).unwrap().len(), 0, "B's isn't touched");

    // Forgetting A drops all of A's, none of B's.
    mirror.set_servers(vec![info(B, ServerState::Connected)]);
    assert!(mirror.transcript(r(A, "t1")).is_none());
    assert!(mirror.summary(r(A, "t1")).is_none());
    assert_eq!(mirror.presence(r(A, "t1")), Presence::Forgotten);
    assert!(mirror.transcript(r(B, "t1")).is_some());
}

#[test]
fn subscriptions_are_counted() {
    let mut mirror = Mirror::default();
    mirror.set_servers(vec![info(A, ServerState::Connected)]);
    let open = Sub::Open { server: A.into(), thread: "t1".into() };
    let close = Sub::Close { server: A.into(), thread: "t1".into() };
    assert_eq!(mirror.set_consumers(&shown(&[(A, "t1", 1)])), std::slice::from_ref(&open));
    mirror.apply(
        A,
        Changes {
            transcripts: vec![patch("t1", true, vec![notice(1, 0, "a")], 1)],
            ..Changes::default()
        },
    );
    // A second view: no second open (which would reset it).
    assert!(mirror.set_consumers(&shown(&[(A, "t1", 2)])).is_empty());
    // One goes: still subscribed, nothing discarded.
    assert!(mirror.set_consumers(&shown(&[(A, "t1", 1)])).is_empty());
    assert_eq!(texts(mirror.transcript(r(A, "t1")).unwrap()), ["a"]);
    // The last goes: unsubscribed, kept as a read cache.
    assert_eq!(mirror.set_consumers(&shown(&[])), [close]);
    let held = mirror.transcript(r(A, "t1")).unwrap();
    assert!(!held.live());
    assert_eq!(texts(held), ["a"]);
    // Shown again: subscribed again, and what's held stays readable while
    // the reopen's empty reset waits for its reply.
    assert_eq!(mirror.set_consumers(&shown(&[(A, "t1", 1)])), [open]);
    let reopened = RawPatch { loaded: false, ..patch("t1", true, Vec::new(), 0) };
    mirror.apply(A, Changes { transcripts: vec![reopened], ..Changes::default() });
    let held = mirror.transcript(r(A, "t1")).unwrap();
    assert_eq!(texts(held), ["a"]);
    assert!(!held.loaded);
    // A thread of a server that isn't paired isn't subscribed to.
    assert!(mirror.set_consumers(&shown(&[(A, "t1", 1), (B, "t9", 1)])).is_empty());
}

#[test]
fn patches_follow_the_client_and_keep_unchanged_revisions() {
    let mut mirror = Mirror::default();
    mirror.set_servers(vec![info(A, ServerState::Connected)]);
    mirror.set_consumers(&shown(&[(A, "t1", 1)]));
    let first = patch("t1", true, vec![notice(1, 0, "a"), notice(2, 1, "b")], 2);
    mirror.apply(A, Changes { transcripts: vec![first], ..Changes::default() });
    let revs = |m: &Mirror| m.transcript(r(A, "t1")).unwrap().keys().collect::<Vec<_>>();
    let before = revs(&mirror);
    // b changes, c comes.
    let delta = patch("t1", false, vec![notice(2, 1, "b2"), notice(3, 2, "c")], 3);
    mirror.apply(A, Changes { transcripts: vec![delta], ..Changes::default() });
    let after = revs(&mirror);
    assert_eq!(texts(mirror.transcript(r(A, "t1")).unwrap()), ["a", "b2", "c"]);
    assert_eq!(after[0], before[0], "a didn't change");
    assert_ne!(after[1].1, before[1].1);
    // Earlier items come: the list is reset, a and b2 keep their revisions.
    let mut earlier = patch(
        "t1",
        true,
        vec![notice(0, 0, "z"), notice(1, 1, "a"), notice(2, 2, "b2"), notice(3, 3, "c")],
        4,
    );
    earlier.earlier = 0;
    mirror.apply(A, Changes { transcripts: vec![earlier], ..Changes::default() });
    let reset = revs(&mirror);
    assert_eq!(&reset[1..], &after[..]);
    // Expanding an item changes its revision, and drops with it.
    assert!(mirror.toggle_expanded(r(A, "t1"), 3));
    let held = mirror.transcript(r(A, "t1")).unwrap();
    assert!(held.expanded(3));
    assert_ne!(held.keys().last(), reset.last().copied());
    let shorter = patch("t1", false, Vec::new(), 2);
    mirror.apply(A, Changes { transcripts: vec![shorter], ..Changes::default() });
    let held = mirror.transcript(r(A, "t1")).unwrap();
    assert_eq!(held.len(), 2);
    assert!(!held.expanded(3));
}

#[test]
fn the_read_cache_is_bounded_and_never_evicts_what_is_shown() {
    let text = "x".repeat(1000);
    let one = item_bytes(&notice(1, 0, &text));
    // Room for two transcripts no view shows.
    let mut mirror = Mirror::with_cache(2 * one);
    mirror.set_servers(vec![info(A, ServerState::Connected)]);
    let fill = |mirror: &mut Mirror, thread: &str| {
        let p = patch(thread, true, vec![notice(1, 0, &text)], 1);
        mirror.apply(A, Changes { transcripts: vec![p], ..Changes::default() });
    };
    for (i, thread) in ["t1", "t2", "t3", "t4"].into_iter().enumerate() {
        mirror.set_consumers(&shown(&[(A, thread, 1)]));
        fill(&mut mirror, thread);
        assert!(mirror.transcript(r(A, thread)).unwrap().live(), "{i}");
    }
    // Only t4 is shown now: t1 was shown least recently, so it goes first.
    mirror.set_consumers(&shown(&[(A, "t4", 1)]));
    assert!(mirror.held_bytes() <= 3 * one);
    assert!(mirror.transcript(r(A, "t1")).is_none());
    assert!(mirror.transcript(r(A, "t2")).is_some());
    assert!(mirror.transcript(r(A, "t3")).is_some());
    assert!(mirror.transcript(r(A, "t4")).is_some());
    // However big, a shown one stays.
    let mut tiny = Mirror::with_cache(0);
    tiny.set_servers(vec![info(A, ServerState::Connected)]);
    tiny.set_consumers(&shown(&[(A, "t1", 1)]));
    fill(&mut tiny, "t1");
    assert!(tiny.transcript(r(A, "t1")).is_some());
    tiny.set_consumers(&shown(&[]));
    assert!(tiny.transcript(r(A, "t1")).is_none(), "evicted once no view shows it");
}

#[test]
fn patches_for_threads_nobody_shows_are_dropped() {
    let mut mirror = Mirror::default();
    mirror.set_servers(vec![info(A, ServerState::Connected)]);
    let stray = patch("t1", true, vec![notice(1, 0, "a")], 1);
    let applied = mirror.apply(A, Changes { transcripts: vec![stray], ..Changes::default() });
    assert!(applied.items.is_empty());
    assert!(mirror.transcript(r(A, "t1")).is_none());
    // A server that isn't paired (a pairing): nothing kept at all.
    let applied = mirror.apply(B, synced(vec![project("/p", &["t1"])], Vec::new()));
    assert_eq!(applied, Applied::default());
}

#[test]
fn a_removal_without_a_new_list_is_confirmed() {
    let mut mirror = Mirror::default();
    mirror.set_servers(vec![info(A, ServerState::Connected)]);
    mirror.apply(A, synced(vec![project("/p", &["t1", "t2"])], vec![summary("t1", "/p")]));
    let removed = Changes { removed_threads: vec!["t1".into()], ..Changes::default() };
    mirror.apply(A, removed);
    assert_eq!(mirror.presence(r(A, "t1")), Presence::Removed);
    assert_eq!(mirror.presence(r(A, "t2")), Presence::Present);
    assert_eq!(mirror.server(A).unwrap().projects[0].threads, ["t2"]);
}

#[test]
fn details_belong_to_the_item_as_it_was_asked_for() {
    use hal_remote_client::{DetailKey, DetailState, DetailUpdate};
    use proto::DetailPart::ToolOutput;
    let mut m = Mirror::default();
    m.set_servers(vec![info(A, ServerState::Connected)]);
    m.apply(A, synced(vec![project("/p", &["t"])], vec![summary("t", "/p")]));
    m.set_consumers(&shown(&[(A, "t", 1)]));
    let with_rev = |rev| {
        let mut item = notice(1, 0, "x");
        item.meta = Some(Box::new(proto::ItemMeta { rev, ..Default::default() }));
        item
    };
    let held_rev = |m: &Mirror| m.transcript(r(A, "t")).unwrap().keys().next().unwrap().1;
    m.apply(
        A,
        Changes { transcripts: vec![patch("t", true, vec![with_rev(5)], 1)], ..Default::default() },
    );
    // Asked once per revision: a second ask while it loads starts nothing.
    assert!(m.detail_asked(r(A, "t"), 1, &[ToolOutput]));
    assert!(!m.detail_asked(r(A, "t"), 1, &[ToolOutput]));
    assert_eq!(m.transcript(r(A, "t")).unwrap().detail_state(1), Some((true, None, false)));
    let before = held_rev(&m);
    let key = DetailKey { thread: "t".into(), item: 1, part: ToolOutput };
    let ready = DetailState::Ready { text: "the whole output".into(), truncated: true };
    let update = DetailUpdate { key: key.clone(), rev: 5, state: ready };
    assert_eq!(m.detail(A, update), Some(1));
    // Its row draws again, with the whole of it.
    assert_ne!(held_rev(&m), before);
    let held = m.transcript(r(A, "t")).unwrap();
    assert_eq!(held.detail(held.item(1).unwrap(), ToolOutput), Some("the whole output"));
    assert_eq!(held.detail_state(1), Some((false, None, true)));
    // The item changed: what came was for the one before, and it's asked again.
    m.apply(
        A,
        Changes {
            transcripts: vec![patch("t", false, vec![with_rev(6)], 1)],
            ..Default::default()
        },
    );
    let held = m.transcript(r(A, "t")).unwrap();
    assert_eq!(held.detail(held.item(1).unwrap(), ToolOutput), None);
    assert!(m.detail_asked(r(A, "t"), 1, &[ToolOutput]));
    // A detail for a thread nobody holds changes nothing.
    let stray = DetailUpdate {
        key: DetailKey { thread: "other".into(), ..key },
        rev: 1,
        state: DetailState::Loading,
    };
    assert_eq!(m.detail(A, stray), None);
}

/// Look-alike computers are named apart, like the plugin SDK's
/// `remote::disambiguated`: four digits, more when those collide too.
#[test]
fn look_alike_computers_get_growing_id_suffixes() {
    let servers = [
        ("0123456789ab3f9a", "Ada's MacBook Pro"),
        ("fedcba98765b3f9a", "ada's macbook pro "),
        ("1111", "Studio"),
    ];
    let name = |id| super::display_name(servers, id);
    assert_eq!(name("0123456789ab3f9a").as_deref(), Some("Ada's MacBook Pro (…ab3f9a)"));
    assert_eq!(name("fedcba98765b3f9a").as_deref(), Some("ada's macbook pro (…5b3f9a)"));
    assert_eq!(name("1111").as_deref(), Some("Studio"));
    assert_eq!(name("2222"), None);
}

/// The same table as the plugin SDK's `remote::disambiguated` test: the
/// host's copy must name computers as plugins do.
#[test]
fn display_names_match_the_sdks_table() {
    // Each row: the paired computers (id, name), then their names.
    type Row<'a> = (&'a [(&'a str, &'a str)], &'a [&'a str]);
    let table: [Row<'_>; 3] = [
        (
            &[("0123456789a13f9a", "Box"), ("fedcba9876523f9a", "Box")],
            &["Box (…13f9a)", "Box (…23f9a)"],
        ),
        (
            &[("0000000000013f9a", "Box"), ("0000000000023f9a", "Box")],
            &["Box (…13f9a)", "Box (…23f9a)"],
        ),
        (
            &[
                ("0123456789ab3f9a", "Box"),
                ("fedcba9876543f9b", "Box"),
                ("1111111111111111", "Box (…3f9a)"),
            ],
            &["Box (…b3f9a)", "Box (…43f9b)", "Box (…3f9a)"],
        ),
    ];
    for (servers, names) in table {
        let got: Vec<String> = servers
            .iter()
            .map(|(id, _)| super::display_name(servers.iter().copied(), id).unwrap())
            .collect();
        assert_eq!(got, names, "{servers:?}");
    }
}

#[test]
fn incremental_apply_matches_full_recompute_and_shares_arcs() {
    let initial: Vec<Arc<proto::Item>> =
        (0..4u64).map(|i| Arc::new(notice(i + 1, i, &format!("item-{i}")))).collect();
    let mut held = Held::default();
    let mut next_rev = 0;

    let reset_patch = RawPatch {
        thread: "t1".into(),
        reset: true,
        earlier: 0,
        len: 4,
        items: initial.clone(),
        loaded: true,
        loading_earlier: false,
        error: None,
        waiting_for_visit: false,
    };
    held.apply(reset_patch, &mut next_rev);
    for (orig, stored) in initial.iter().zip(&held.items) {
        assert!(Arc::ptr_eq(orig, stored));
    }
    held.expanded.insert(1);
    held.expanded.insert(4);

    let assert_consistent = |held: &Held| {
        let expected_places: HashMap<u64, usize> =
            held.items.iter().enumerate().map(|(i, item)| (item.id, i)).collect();
        let expected_item_bytes: usize = held.items.iter().map(|i| item_bytes(i)).sum();
        assert_eq!(held.places, expected_places);
        assert_eq!(held.item_bytes_total, expected_item_bytes);
        assert_eq!(held.bytes, expected_item_bytes + held.detail_bytes());
    };
    assert_consistent(&held);

    // Replace existing item in place + append new item.
    held.apply(
        patch("t1", false, vec![notice(2, 1, "item-1-longer-text"), notice(5, 4, "item-4")], 5),
        &mut next_rev,
    );
    assert_consistent(&held);
    assert!(held.expanded.contains(&1) && held.expanded.contains(&4));

    // Truncate back to 3 items: drops id 4 and 5, clears expanded for id 4.
    held.apply(patch("t1", false, Vec::new(), 3), &mut next_rev);
    assert_consistent(&held);
    assert!(held.expanded.contains(&1) && !held.expanded.contains(&4));

    // Replace slot with a different item id: updates places and clears old id from expanded.
    held.apply(patch("t1", false, vec![notice(99, 0, "replaced-root")], 3), &mut next_rev);
    assert_consistent(&held);
    assert!(!held.expanded.contains(&1));
}

#[gpui::test]
fn an_offscreen_tab_keeps_its_subscription_until_closed(app: &mut gpui::TestAppContext) {
    use crate::computers::{Remotes, views_shown};

    app.update(|cx| {
        let mirror = &mut cx.default_global::<Remotes>().mirror;
        mirror.set_servers(vec![info(A, ServerState::Connected)]);
        let tab = [format!("thread:{}", qualify(A, "t1"))];
        let other = [String::from("thread:local"), format!("thread:{}", qualify(B, "t2"))];

        views_shown(&tab, &[], cx);
        let first = patch("t1", true, vec![notice(1, 0, "before")], 1);
        cx.global_mut::<Remotes>()
            .mirror
            .apply(A, Changes { transcripts: vec![first], ..Changes::default() });

        views_shown(&other, &tab, cx);
        let mirror = &mut cx.global_mut::<Remotes>().mirror;
        mirror.relinked(A);
        assert_eq!(mirror.live(A), ["t1"], "reconnect must include hidden tabs");
        assert!(mirror.live(B).is_empty(), "not paired");
        let next = patch("t1", false, vec![notice(2, 1, "while away")], 2);
        let mut unseen = summary("t1", "/p");
        unseen.unseen = true;
        mirror.apply(
            A,
            Changes { threads: vec![unseen], transcripts: vec![next], ..Changes::default() },
        );

        views_shown(&tab, &[], cx);
        let mirror = &cx.global::<Remotes>().mirror;
        assert_eq!(texts(mirror.transcript(r(A, "t1")).unwrap()), ["before", "while away"]);
        assert!(mirror.summary(r(A, "t1")).unwrap().unseen);

        views_shown(&other, &[], cx);
        assert!(cx.global::<Remotes>().mirror.live(A).is_empty());
    });
}
