use super::*;

const A: &str = "aaaaaaaaaaaaaaaa";

fn commands_want(server: &str) -> Want {
    Want::Commands { server: server.into(), list: CommandList::Thread("t1".into()), skills: false }
}

fn files_want(query: &str) -> Want {
    Want::Files { server: A.into(), cwd: "/p".into(), query: query.into() }
}

fn command(name: &str) -> proto::Command {
    proto::Command { name: name.into(), ..proto::Command::default() }
}

#[test]
fn asks_once_then_keeps_what_came() {
    let mut lists = Lists::default();
    let want = commands_want(A);
    assert_eq!(Entry::read(lists.commands.get(&want)), (None, true));
    lists.asked(&want);
    // Waiting for the answer: not asked again.
    assert_eq!(Entry::read(lists.commands.get(&want)), (None, false));
    lists.answered(&want, Ok(Response::Commands { commands: vec![command("compact")] }));
    let (came, again) = Entry::read(lists.commands.get(&want));
    assert_eq!(came.map(|c| c[0].name.as_str()), Some("compact"));
    assert!(!again);
}

#[test]
fn an_empty_list_is_asked_again_soon() {
    let mut lists = Lists::default();
    let want = commands_want(A);
    lists.asked(&want);
    lists.answered(&want, Ok(Response::Commands { commands: Vec::new() }));
    if let Some(Entry::Came(_, at)) = lists.commands.get_mut(&want) {
        *at -= FRESH_EMPTY * 2;
    }
    assert!(Entry::read(lists.commands.get(&want)).1);
}

#[test]
fn a_failure_is_forgotten_and_asked_again() {
    let mut lists = Lists::default();
    let want = files_want("ma");
    lists.asked(&want);
    lists.answered(&want, Err(Error::NotConnected));
    assert!(lists.files.is_empty());
    assert!(!lists.old.contains(A));
}

#[test]
fn a_computer_without_the_feature_stops_being_asked_until_it_reconnects() {
    let mut lists = Lists::default();
    let want = commands_want(A);
    lists.asked(&want);
    lists.answered(&want, Err(Error::Host { reason: NOT_OFFERED.into() }));
    assert!(lists.old.contains(A));
    lists.reconnected(A);
    assert!(!lists.old.contains(A));
}

#[test]
fn reconnecting_forgets_only_that_computers_lists() {
    let mut lists = Lists::default();
    let other = "bbbbbbbbbbbbbbbb";
    for want in [commands_want(A), commands_want(other)] {
        lists.asked(&want);
        lists.answered(&want, Ok(Response::Commands { commands: vec![command("x")] }));
    }
    lists.asked(&files_want("q"));
    lists.reconnected(A);
    assert!(lists.commands.contains_key(&commands_want(other)));
    assert!(!lists.commands.contains_key(&commands_want(A)));
    assert!(lists.files.is_empty());
}

#[test]
fn keeps_only_the_latest_searches() {
    let mut lists = Lists::default();
    for i in 0..KEPT_SEARCHES + 5 {
        let want = files_want(&format!("q{i}"));
        lists.asked(&want);
        lists.answered(&want, Ok(Response::Files { paths: vec![format!("f{i}")] }));
    }
    assert_eq!(lists.files.len(), KEPT_SEARCHES);
    assert!(lists.files.iter().all(|(w, _)| *w != files_want("q0")));
    // A late answer for a search no longer kept is dropped.
    lists.answered(&files_want("q0"), Ok(Response::Files { paths: vec!["late".into()] }));
    assert_eq!(lists.files.len(), KEPT_SEARCHES);
}

#[test]
fn a_search_on_its_way_shows_the_last_answer_narrowed_to_it() {
    let mut lists = Lists::default();
    let first = files_want("m");
    lists.asked(&first);
    let paths = vec!["src/main.rs".into(), "README.md".into(), "docs/manual.md".into()];
    lists.answered(&first, Ok(Response::Files { paths }));
    let next = files_want("mai");
    lists.asked(&next);
    let (shown, again) = lists.search(&next, 10);
    assert_eq!(shown, ["src/main.rs"]);
    assert!(!again, "asked already");
    // Another folder's answers don't stand in.
    let elsewhere = Want::Files { server: A.into(), cwd: "/q".into(), query: "mai".into() };
    assert_eq!(lists.search(&elsewhere, 10), (Vec::new(), true));
    // Once it came, it's its own answer.
    lists.answered(&next, Ok(Response::Files { paths: vec!["main.c".into()] }));
    assert_eq!(lists.search(&next, 10).0, ["main.c"]);
}
