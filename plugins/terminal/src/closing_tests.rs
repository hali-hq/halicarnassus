use super::*;

const T: &str = "term-1";
const DEV: &str = "dev-a";
const OTHER: &str = "dev-b";
const NOW: u64 = 10_000;

fn terminal(ids: &[&str]) -> Terminal {
    Terminal {
        tabs: ids
            .iter()
            .map(|id| Term { id: (*id).to_owned(), cwd: "/repo".into(), ..Term::default() })
            .collect(),
        ..Terminal::default()
    }
}

fn reload(t: &Terminal) -> Terminal {
    util::restore::<Terminal>(Some(t.session())).unwrap()
}

/// Nothing else shows it.
fn clear() -> Showing {
    Showing::default()
}

fn pinned(t: &Terminal, device: &str) -> bool {
    t.pins.iter().any(|p| p.process == T && p.device == device)
}

#[test]
fn a_close_with_nothing_else_needing_the_shell_ends_it() {
    let mut t = terminal(&[T]);
    t.pin(T, DEV);
    assert!(t.close_for(DEV, T, clear()));
    assert!(!pinned(&t, DEV));
    assert!(t.retained.is_empty());
}

#[test]
fn anything_still_showing_it_keeps_it_retained() {
    let shown = [
        Showing { layout: true, ..clear() },
        Showing { remote: true, ..clear() },
        Showing { here: true, ..clear() },
    ];
    for showing in shown {
        let mut t = terminal(&[T]);
        t.pin(T, DEV);
        assert!(!t.close_for(DEV, T, showing), "{showing:?}");
        assert!(!pinned(&t, DEV), "the closing device's pin goes");
        assert_eq!(t.retained, [T], "{showing:?}");
        assert!(t.protected(T));
    }
    // Another device's pin (an offline computer's tab), a migrated pin, or
    // this computer's ctrl-` park.
    for keeper in [OTHER, MIGRATED, "parked"] {
        let mut t = terminal(&[T]);
        t.pin(T, DEV);
        if keeper == "parked" {
            t.parked.push(T.into());
        } else {
            t.pin(T, keeper);
        }
        assert!(!t.close_for(DEV, T, clear()), "{keeper}");
        assert_eq!(t.retained, [T]);
    }
}

#[test]
fn membership_words() {
    assert_eq!(Membership::parse("yes"), Membership::Yes);
    assert_eq!(Membership::parse("no"), Membership::No);
    assert_eq!(Membership::parse("unsure"), Membership::Unsure);
    assert_eq!(Membership::parse("garbage"), Membership::Unsure);
}

#[test]
fn unpairing_drops_pins_but_not_migrated_pins() {
    let mut t = terminal(&[T, "term-2"]);
    t.pin(T, DEV);
    t.pin("term-2", MIGRATED);
    assert!(t.keep_devices(&[OTHER.to_owned()]));
    assert!(t.pins.iter().all(|p| p.device == MIGRATED));
    assert!(!t.protected(T) && t.protected("term-2"));
    assert!(!t.keep_devices(&[]), "nothing more");
}

#[test]
fn a_restart_moves_the_records() {
    let mut t = terminal(&[T]);
    t.pin(T, DEV);
    t.retain(T);
    t.tabs[0].id = "term-2".into();
    t.move_records(T, "term-2");
    assert_eq!(t.pins[0].process, "term-2");
    assert_eq!(t.retained, ["term-2"]);
}

#[test]
fn a_retained_shell_parks_after_a_passive_loss_and_goes_when_it_ends() {
    let mut t = terminal(&[T]);
    t.pin(T, DEV);
    // A closes while this window shows it: retained, and A's pin goes.
    assert!(!t.close_for(DEV, T, Showing { here: true, ..clear() }));
    assert!(t.pins.is_empty() && t.protected(T));
    // This window loses it passively (navigation, a plugin's close).
    t.note_shown(&Shown { here: vec![T.into()], elsewhere: Vec::new(), kept: Some(Vec::new()) });
    let gone = Shown { here: Vec::new(), elsewhere: Vec::new(), kept: Some(Vec::new()) };
    let (_, round) = t.note_shown(&gone);
    // A round is armed (it left the window), but it isn't due.
    let round = round.expect("left the window");
    assert!(t.due(round, &gone).is_empty());
    // It ends (the shell exited): no longer protected, it goes.
    t.tabs[0].exited = Some(Some(0));
    assert!(!t.protected(T));
    let (_, round) = t.note_shown(&gone);
    assert_eq!(t.due(round.unwrap(), &gone), [T]);
}

#[test]
fn this_computers_explicit_close() {
    // Nothing else needs it: ends, retained mark or not.
    let mut t = terminal(&[T]);
    t.retain(T);
    assert_eq!(t.local_closed(T, clear()), Some(true));
    // A phone still shows it: parked, retained, and it stays parked after
    // the phone leaves.
    let mut t = terminal(&[T]);
    t.retain(T);
    assert_eq!(t.local_closed(T, Showing { remote: true, ..clear() }), Some(false));
    assert!(t.protected(T));
    let gone = Shown { here: Vec::new(), elsewhere: Vec::new(), kept: Some(Vec::new()) };
    t.note_shown(&Shown { here: Vec::new(), elsewhere: vec![T.into()], kept: Some(Vec::new()) });
    assert_eq!(t.note_shown(&gone).1, None, "parked, never due");
    // The layout has it again (undone), or can't say: parked, retained.
    let mut t = terminal(&[T]);
    t.pin(T, DEV);
    assert_eq!(t.local_closed(T, Showing { layout: true, ..clear() }), Some(false));
    assert_eq!(t.retained, [T]);
    // Any device's pin, or a ctrl-` park, keeps it.
    for block in ["pin", "parked"] {
        let mut t = terminal(&[T]);
        t.retain(T);
        if block == "pin" {
            t.pin(T, DEV);
        } else {
            t.parked.push(T.into());
        }
        assert_eq!(t.local_closed(T, clear()), Some(false), "{block}");
    }
    // A terminal no computer has shown keeps the ordinary reaper.
    let mut t = terminal(&[T]);
    assert_eq!(t.local_closed(T, clear()), None);
    assert!(t.retained.is_empty());
}

/// A load hides a pending kill's terminal and kills it again; an exited
/// one is done.
#[test]
fn a_load_kills_pending_kills_again() {
    let mut t = terminal(&[T]);
    t.kills.push(Kill { process: T.into(), created: None });
    let mut back = reload(&t);
    let running = [T.to_owned()];
    assert_eq!(back.park_kills(&running, NOW), running);
    assert!(back.closing.contains(&T.to_owned()));
    assert_eq!(back.park_kills(&running, NOW), running);
    assert_eq!(back.closing.iter().filter(|c| *c == T).count(), 1, "hidden once");
    assert!(back.park_kills(&[], NOW).is_empty(), "exited: done");
}

/// A session saved by the earlier build of closing (with holds, decided
/// closes and a generation counter) still loads: those are ignored, and
/// what's kept stays.
#[test]
fn an_earlier_session_with_holds_and_decisions_still_loads() {
    let saved = r#"{
        "tabs": [{"id": "term-1", "cwd": "/repo"}],
        "pins": [{"process": "term-1", "device": "dev-a"}],
        "holds": [{"process": "term-1", "device": "dev-a", "generation": 4, "context": "{}"}],
        "retained": ["term-1"],
        "decided": [{"device": "dev-a", "close": "00", "process": "term-1", "generation": 3,
                     "boot": "b", "outcome": "closed", "why": "", "at": 5}],
        "kills": [{"process": "term-9", "close": "00"}],
        "next_generation": 4
    }"#;
    let t = util::restore::<Terminal>(Some(saved.to_owned())).unwrap();
    assert_eq!(t.tabs.len(), 1);
    assert!(pinned(&t, DEV));
    assert_eq!(t.retained, [T]);
    assert_eq!(t.kills, [Kill { process: "term-9".into(), created: None }]);
    assert!(t.protected(T));
}

/// What an older build reads (stage 1's `computer_seen`) still names what
/// a computer showed, so it parks those shells rather than reaping them;
/// read back here, the field adds no migrated pins.
#[test]
fn an_older_build_still_sees_pinned_terminals_as_shown_by_a_computer() {
    /// The fields a stage-1 build reads.
    #[derive(Default)]
    struct StageOne {
        tabs: Vec<Term>,
        parked: Vec<String>,
        computer_seen: Vec<String>,
    }
    persist!(StageOne { tabs, parked, computer_seen });
    let mut t = terminal(&[T, "term-2", "term-3"]);
    t.pin(T, DEV);
    t.pin(T, OTHER);
    t.pin("term-2", MIGRATED);
    t.retain("term-3");
    let saved = Some(t.session());
    let old = util::restore::<StageOne>(saved.clone()).unwrap();
    assert_eq!(old.computer_seen, [T, "term-2", "term-3"]);
    assert_eq!(old.tabs.len(), 3);
    // This build: the pins as they were, no migrated pin added.
    let mut back = util::restore::<Terminal>(saved).unwrap();
    back.migrate_seen();
    assert_eq!(back.pins, t.pins);
    assert!(back.computer_seen.is_empty());
}

fn created(create: &str) -> Created {
    Created { device: DEV.into(), create: create.into(), project: "p".into(), cwd: "/repo".into() }
}

/// A computer's running terminal that a close ends keeps its create,
/// counted and answered `ended`, in its pending kill until the exit is
/// seen; only then is it buried.
#[test]
fn a_closed_creates_reservation_lasts_until_its_exit() {
    let mut t = terminal(&[]);
    for n in 0..CREATED_PER_DEVICE {
        let id = if n == 0 { T.to_owned() } else { format!("term-x-{n}") };
        t.tabs.push(Term {
            id,
            cwd: "/repo".into(),
            created_by: Some(created(&format!("c{n}"))),
            ..Term::default()
        });
    }
    t.kills.push(Kill { process: T.into(), created: None });
    assert_eq!(t.remove_terminal(T, NOW), Some(false), "still running");
    assert!(t.tombstones.is_empty(), "not buried before its exit");
    assert_eq!(t.kills[0].created, Some(created("c0")));
    // Its create is answered `ended`, and still takes its slot.
    assert_eq!(t.create_step(&created("c0"), NOW), CreateStep::Refuse(CREATE_ENDED));
    assert_eq!(t.create_step(&created("new"), NOW), CreateStep::Refuse(CREATE_FULL));
    // Gone after a reload: buried then.
    let mut back = reload(&t);
    assert!(back.park_kills(&[], NOW + 5).is_empty());
    assert_eq!(back.tombstones.len(), 1);
    assert_eq!(back.tombstones[0].ended_at, NOW + 5);
    // Its exit seen: buried, the slot free.
    t.end_kill(T, NOW + 7);
    assert!(t.kills.is_empty());
    assert_eq!(t.tombstones.len(), 1);
    assert_eq!(t.create_step(&created("c0"), NOW + 8), CreateStep::Refuse(CREATE_ENDED));
    assert!(matches!(t.create_step(&created("new"), NOW + 8), CreateStep::Spawn(_)));
}

// ---- park-released --------------------------------------------------------------

fn names(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|s| (*s).to_owned()).collect()
}

fn refs(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| format!("terminal:{id}")).collect()
}

fn shown_as(here: &[&str], kept: &[&str]) -> Shown {
    Shown { here: names(here), elsewhere: Vec::new(), kept: Some(names(kept)) }
}

/// A seen, unpinned shell only an archived thread's tab kept in its Back
/// history is parked, and the kept list letting go of it (and any render
/// after) never makes it due.
#[test]
fn a_terminal_only_an_archived_tabs_history_kept_is_parked_not_ended() {
    let mut t = terminal(&["term-1", "term-2"]);
    t.note_shown(&shown_as(&["term-1", "term-2"], &[]));
    let kept = shown_as(&["term-2"], &["term-1"]);
    t.note_shown(&kept);
    t.note_shown(&kept);
    assert!(t.missing.is_empty());
    let mut asked = refs(&["term-1"]);
    asked.push("remote:0123456789abcdef:terminal:x".into());
    assert_eq!(t.park_released(&asked, &names(&["term-2"])), asked);
    assert_eq!(reload(&t).parked, names(&["term-1"]));
    let after = shown_as(&["term-2"], &[]);
    t.note_shown(&after);
    t.note_shown(&after);
    assert!(t.missing.is_empty(), "parked: never missing");
    for round in 0..=t.reap_round {
        assert!(t.due(round, &after).is_empty());
    }
}

/// One on screen in the last frame isn't answered: the layout keeps it
/// released. When a later frame has dropped that view, the next ask parks
/// it.
#[test]
fn a_terminal_on_screen_stays_released_until_its_view_goes() {
    let mut t = terminal(&["term-1", "term-2"]);
    t.tabs[1].exited = Some(Some(0));
    let asked = refs(&["term-1", "term-2", "gone"]);
    // Ended and gone ones need no park; the shown one waits.
    assert_eq!(t.park_released(&asked, &names(&["term-1"])), refs(&["term-2", "gone"]));
    assert!(t.parked.is_empty());
    assert_eq!(t.park_released(&refs(&["term-1"]), &[]), refs(&["term-1"]));
    assert_eq!(t.parked, names(&["term-1"]));
}
