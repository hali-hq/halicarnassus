use super::*;

const T: &str = "term-1";
const DEV: &str = "dev-a";
const OTHER: &str = "dev-b";
const BOOT: &str = "boot-1";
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
    util::restore::<Terminal>(util::save(t)).unwrap()
}

fn close_id(n: u32) -> String {
    format!("{n:032x}")
}

/// Every fact clear: nothing shows it, the layout doesn't have it.
fn clear() -> Facts {
    Facts { access: true, membership: Membership::No, remote_live: false, own_live: false }
}

fn decide(t: &mut Terminal, close: u32, generation: u64, facts: Facts) -> Option<Decision> {
    t.decide(DEV, &close_id(close), T, generation, BOOT, facts, Here::default(), NOW)
}

fn outcome(d: Option<Decision>) -> (&'static str, &'static str) {
    let d = d.expect("decided");
    (d.outcome, d.why)
}

fn pinned(t: &Terminal, device: &str) -> bool {
    t.pins.iter().any(|p| p.process == T && p.device == device)
}

#[test]
fn a_close_with_nothing_else_needing_the_shell_ends_it() {
    let mut t = terminal(&[T]);
    t.pin(T, DEV);
    let generation = t.hold(T, DEV, "ctx", NOW).unwrap();
    let d = decide(&mut t, 1, generation, clear()).unwrap();
    assert_eq!((d.outcome, d.why, d.ends), ("closed", "", true));
    assert!(!pinned(&t, DEV));
    assert_eq!(t.kills, [Kill { process: T.into(), close: close_id(1), created: None }]);
    // Spent: a replay with the same generation finds no hold.
    assert_eq!(decide(&mut t, 2, generation, clear()), None);
}

#[test]
fn each_rule_in_order() {
    // Access gone: not offered, recorded, the pin stays.
    let mut t = terminal(&[T]);
    t.pin(T, DEV);
    let g = t.hold(T, DEV, "ctx", NOW).unwrap();
    let denied = Facts { access: false, membership: Membership::Unsure, ..clear() };
    assert_eq!(outcome(decide(&mut t, 1, g, denied)), ("not_offered", ""));
    assert!(pinned(&t, DEV) && t.retained.is_empty());

    // Unsure, by the layout or by a recent departure from the window.
    for here in [Here::default(), Here { shown: false, left: true }] {
        let mut t = terminal(&[T]);
        t.pin(T, DEV);
        let g = t.hold(T, DEV, "ctx", NOW).unwrap();
        let facts =
            if here.left { clear() } else { Facts { membership: Membership::Unsure, ..clear() } };
        let d = t.decide(DEV, &close_id(1), T, g, BOOT, facts, here, NOW);
        assert_eq!(outcome(d), ("retained", "unsure"));
        assert!(pinned(&t, DEV), "the device's pin stays");
        assert_eq!(t.retained, [T]);
    }

    // Shown: the layout has it, this window draws it, or a view elsewhere.
    for (facts, here) in [
        (Facts { membership: Membership::Yes, ..clear() }, Here::default()),
        (clear(), Here { shown: true, left: false }),
        (Facts { remote_live: true, ..clear() }, Here::default()),
    ] {
        let mut t = terminal(&[T]);
        t.pin(T, DEV);
        let g = t.hold(T, DEV, "ctx", NOW).unwrap();
        let d = t.decide(DEV, &close_id(1), T, g, BOOT, facts, here, NOW);
        assert_eq!(outcome(d), ("retained", "shown"));
        assert!(!pinned(&t, DEV), "its own mounts aren't among them: the pin goes");
        assert!(t.protected(T), "retained");
    }
    // Its own other connection shows it: the pin stays, and the
    // generation is spent all the same.
    let mut t = terminal(&[T]);
    t.pin(T, DEV);
    let g = t.hold(T, DEV, "ctx", NOW).unwrap();
    let own = Facts { remote_live: true, own_live: true, ..clear() };
    assert_eq!(outcome(decide(&mut t, 1, g, own)), ("retained", "shown"));
    assert!(pinned(&t, DEV));
    assert_eq!(decide(&mut t, 2, g, clear()), None, "a replay is stale");

    // Held: another device's pin, a migrated pin, or this computer's
    // ctrl-` park.
    for keep in ["other", "migrated", "parked"] {
        let mut t = terminal(&[T]);
        t.pin(T, DEV);
        match keep {
            "other" => drop(t.pin(T, OTHER)),
            "migrated" => drop(t.pin(T, MIGRATED)),
            _ => t.parked.push(T.into()),
        }
        let g = t.hold(T, DEV, "ctx", NOW).unwrap();
        assert_eq!(outcome(decide(&mut t, 1, g, clear())), ("retained", "held"), "{keep}");
        assert!(!pinned(&t, DEV));
        assert!(t.protected(T) && t.kills.is_empty());
    }
}

#[test]
fn a_resend_gets_the_recorded_answer_and_a_reuse_is_a_mismatch() {
    let mut t = terminal(&[T]);
    t.pin(T, DEV);
    let g = t.hold(T, DEV, "ctx", NOW).unwrap();
    let shown = Facts { remote_live: true, ..clear() };
    assert_eq!(outcome(decide(&mut t, 1, g, shown)), ("retained", "shown"));
    // The viewer disconnects, then the reply is lost and A resends: the
    // same answer, not a new decision.
    let stored = Check::Stored { outcome: "retained".into(), why: "shown".into() };
    assert_eq!(t.check(DEV, &close_id(1), T, g, BOOT, NOW + 60), stored);
    assert_eq!(t.status(DEV, &close_id(1), NOW + 60), Some(("retained".into(), "shown".into())));
    // The same id with another body.
    assert_eq!(t.check(DEV, &close_id(1), T, g + 1, BOOT, NOW), Check::Mismatch);
    assert_eq!(t.check(DEV, &close_id(1), T, g, "boot-2", NOW), Check::Mismatch);
    // Another device's id space is its own.
    assert_eq!(t.check(OTHER, &close_id(1), T, g, BOOT, NOW), Check::NoHold);
    // Expired: no stored answer; the spent generation alone makes it stale.
    assert_eq!(t.check(DEV, &close_id(1), T, g, BOOT, NOW + DECIDED_SECS), Check::NoHold);
    assert_eq!(t.status(DEV, &close_id(1), NOW + DECIDED_SECS), None);
}

#[test]
fn a_not_offered_answer_resends_the_same() {
    let mut t = terminal(&[T]);
    let g = t.hold(T, DEV, "ctx", NOW).unwrap();
    let denied = Facts { access: false, ..clear() };
    assert_eq!(outcome(decide(&mut t, 7, g, denied)), ("not_offered", ""));
    let resend = t.check(DEV, &close_id(7), T, g, BOOT, NOW + 1);
    assert_eq!(resend, Check::Stored { outcome: "not_offered".into(), why: String::new() });
}

#[test]
fn a_newer_attach_rotates_and_a_late_close_for_the_old_one_is_stale() {
    let mut t = terminal(&[T]);
    let g1 = t.hold(T, DEV, "ctx-1", NOW).unwrap();
    let g2 = t.hold(T, DEV, "ctx-2", NOW).unwrap();
    assert!(g2 > g1);
    assert_eq!(t.holds.len(), 1, "rotated, not added");
    assert_eq!(t.check(DEV, &close_id(1), T, g1, BOOT, NOW), Check::Hold(g2, "ctx-2".into()));
    // A stale close changes nothing: the newer generation is untouched.
    assert_eq!(decide(&mut t, 1, g1, clear()), None);
    assert!(t.decided.is_empty());
    assert_eq!(outcome(decide(&mut t, 2, g2, clear())), ("closed", ""));
}

/// 255 other records plus the terminal's gen 1, then a fresh attach, a
/// passive hide and a delayed gen 1 close: stale, and it keeps running.
#[test]
fn at_the_record_limit_a_rotation_still_works_and_gen_one_is_stale() {
    let mut ids: Vec<String> = (0..300).map(|n| format!("other-{n}")).collect();
    ids.push(T.into());
    let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let mut t = terminal(&refs);
    // 200 reserved, 55 decided recently.
    for id in &ids[..200] {
        t.hold(id, DEV, "ctx", NOW).unwrap();
    }
    for (n, id) in ids[200..255].iter().enumerate() {
        let g = t.hold(id, DEV, "ctx", NOW).unwrap();
        let close = close_id(u32::try_from(n).unwrap());
        t.decide(DEV, &close, id, g, BOOT, clear(), Here::default(), NOW).unwrap();
    }
    t.pin(T, DEV);
    let g1 = t.hold(T, DEV, "ctx", NOW).unwrap();
    // Full: a new terminal gets no hold.
    assert_eq!(t.hold(&ids[256], DEV, "ctx", NOW), None);
    // But T's rotates.
    let g2 = t.hold(T, DEV, "ctx", NOW).unwrap();
    // A passive hide: pinned, so it parks.
    t.note_shown(&Shown { here: Vec::new(), elsewhere: vec![T.into()], kept: Some(Vec::new()) });
    let gone = Shown { here: Vec::new(), elsewhere: Vec::new(), kept: Some(Vec::new()) };
    assert_eq!(t.note_shown(&gone).1, None, "never due");
    // The delayed gen 1 close.
    assert_eq!(decide(&mut t, 900, g1, clear()), None);
    assert!(t.tabs.iter().any(|term| term.id == T));
    assert!(t.kills.iter().all(|k| k.process != T));
    assert_eq!(t.check(DEV, &close_id(900), T, g1, BOOT, NOW), Check::Hold(g2, "ctx".into()));
    // Another device still has room.
    assert!(t.hold(T, OTHER, "ctx", NOW).is_some());
}

#[test]
fn records_in_all_are_bounded() {
    let ids: Vec<String> = (0..RECORDS + 1).map(|n| format!("term-{n}")).collect();
    let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let mut t = terminal(&refs);
    for (n, id) in ids[..RECORDS].iter().enumerate() {
        let device = format!("dev-{}", n % 5);
        assert!(t.hold(id, &device, "ctx", NOW).is_some(), "{n}");
    }
    assert_eq!(t.hold(&ids[RECORDS], "dev-9", "ctx", NOW), None);
    // Decided records expire, and make room.
    let mut t = terminal(&refs);
    for (n, id) in ids[..RECORDS_PER_DEVICE].iter().enumerate() {
        let g = t.hold(id, DEV, "ctx", NOW).unwrap();
        let close = close_id(u32::try_from(n).unwrap());
        t.decide(DEV, &close, id, g, BOOT, clear(), Here::default(), NOW).unwrap();
    }
    assert_eq!(t.hold(T, DEV, "ctx", NOW + 1), None);
    assert!(t.hold(T, DEV, "ctx", NOW + DECIDED_SECS).is_some());
}

#[test]
fn gen_one_recovers_by_status_while_gen_two_closes() {
    let mut t = terminal(&[T]);
    t.pin(T, DEV);
    let g1 = t.hold(T, DEV, "ctx", NOW).unwrap();
    // Gen 1 is decided (retained: shown), its reply lost.
    let shown = Facts { remote_live: true, own_live: true, ..clear() };
    assert_eq!(outcome(decide(&mut t, 1, g1, shown)), ("retained", "shown"));
    // Reopened: gen 2; closed again.
    let g2 = t.hold(T, DEV, "ctx", NOW).unwrap();
    // Its own pin and the retained mark don't hold it against its own
    // close: gen 2 closes.
    assert_eq!(outcome(decide(&mut t, 2, g2, clear())), ("closed", ""));
    // Gen 1's status query still finds its own answer.
    assert_eq!(t.status(DEV, &close_id(1), NOW), Some(("retained".into(), "shown".into())));
    assert_eq!(t.status(DEV, &close_id(2), NOW), Some(("closed".into(), String::new())));
}

#[test]
fn unpairing_drops_pins_and_holds_but_not_migrated_pins() {
    let mut t = terminal(&[T, "term-2"]);
    t.pin(T, DEV);
    t.pin("term-2", MIGRATED);
    t.hold(T, DEV, "ctx", NOW);
    assert!(t.keep_devices(&[OTHER.to_owned()]));
    assert!(t.pins.iter().all(|p| p.device == MIGRATED));
    assert!(t.holds.is_empty());
    assert!(!t.protected(T) && t.protected("term-2"));
    assert!(!t.keep_devices(&[]), "nothing more");
}

#[test]
fn a_restart_moves_pins_but_not_holds() {
    let mut t = terminal(&[T]);
    t.pin(T, DEV);
    t.hold(T, DEV, "ctx", NOW);
    t.retain(T);
    t.tabs[0].id = "term-2".into();
    t.move_records(T, "term-2");
    assert_eq!(t.pins[0].process, "term-2");
    assert_eq!(t.retained, ["term-2"]);
    assert!(t.holds.is_empty(), "a close for the old id isn't offered");
}

#[test]
fn a_retained_shell_parks_after_a_passive_loss_and_goes_when_it_ends() {
    let mut t = terminal(&[T]);
    t.pin(T, DEV);
    let g = t.hold(T, DEV, "ctx", NOW).unwrap();
    // A closes while this window shows it: retained, and A's pin goes.
    let d =
        t.decide(DEV, &close_id(1), T, g, BOOT, clear(), Here { shown: true, left: false }, NOW);
    assert_eq!(outcome(d), ("retained", "shown"));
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
    assert_eq!(t.local_closed(T, Some(Membership::No), false, false), Some(true));
    // A phone still shows it: parked, retained, and it stays parked after
    // the phone leaves.
    let mut t = terminal(&[T]);
    t.retain(T);
    assert_eq!(t.local_closed(T, Some(Membership::No), true, false), Some(false));
    assert!(t.protected(T));
    let gone = Shown { here: Vec::new(), elsewhere: Vec::new(), kept: Some(Vec::new()) };
    t.note_shown(&Shown { here: Vec::new(), elsewhere: vec![T.into()], kept: Some(Vec::new()) });
    assert_eq!(t.note_shown(&gone).1, None, "parked, never due");
    // Undone within the settle (cancelled), or unsure: parked, retained
    // added.
    for verdict in [None, Some(Membership::Unsure), Some(Membership::Yes)] {
        // A device's pin left after a remote `retained` gave way.
        let mut t = terminal(&[T]);
        t.pin(T, DEV);
        assert_eq!(t.local_closed(T, verdict, false, false), Some(false));
        assert_eq!(t.retained, [T], "{verdict:?}");
    }
    // Any device's pin, a migrated one, or a ctrl-` park blocks it.
    for block in ["pin", "parked"] {
        let mut t = terminal(&[T]);
        t.retain(T);
        if block == "pin" {
            t.pin(T, DEV);
        } else {
            t.parked.push(T.into());
        }
        assert_eq!(t.local_closed(T, Some(Membership::No), false, false), Some(false));
    }
    // Still in this window: parked.
    let mut t = terminal(&[T]);
    t.retain(T);
    assert_eq!(t.local_closed(T, Some(Membership::No), false, true), Some(false));
    // A terminal no computer has shown keeps the ordinary reaper.
    let mut t = terminal(&[T]);
    assert_eq!(t.local_closed(T, Some(Membership::No), false, false), None);
    assert!(t.retained.is_empty());
}

/// Decision 1 (Astra round 5): a load hides a decided kill's terminal but
/// doesn't end it; the host's `resume-kills` does, whatever call reached
/// the instance first.
#[test]
fn a_load_parks_decided_kills_for_the_hosts_resume() {
    let mut t = terminal(&[T]);
    t.pin(T, DEV);
    let g = t.hold(T, DEV, "ctx", NOW).unwrap();
    assert!(decide(&mut t, 1, g, clear()).unwrap().ends);
    let mut back = reload(&t);
    let running = [T.to_owned()];
    // The attach's part: hidden, still to kill.
    assert_eq!(back.park_kills(&running, NOW), running);
    assert!(back.closing.contains(&T.to_owned()));
    // The resume's: the same, again (it attached first), until it ends.
    assert_eq!(back.park_kills(&running, NOW), running);
    assert_eq!(back.closing.iter().filter(|c| *c == T).count(), 1, "hidden once");
    assert!(back.park_kills(&[], NOW).is_empty(), "exited: done");
}

/// Each durable step, with a crash (a reload from the last save) before
/// and after it.
#[test]
fn crashes_around_each_durable_step() {
    let mut t = terminal(&[T]);
    t.pin(T, DEV);
    // The pin's save: lost before it, it's not there (the host pins again
    // at the next render of a mount); after, it's kept.
    assert!(reload(&t).protected(T));
    // The hold's save.
    let before_hold = reload(&t);
    let g = t.hold(T, DEV, "ctx", NOW).unwrap();
    let after_hold = reload(&t);
    assert!(before_hold.holds.is_empty(), "the attach's reply never left: no hold");
    assert_eq!(after_hold.check(DEV, &close_id(1), T, g, BOOT, NOW), Check::Hold(g, "ctx".into()));
    // The decision's save: lost before it, the hold is unspent and the
    // resend decides; after it, the resend gets the record, and the kill
    // is pending.
    let mut before_decide = reload(&after_hold);
    assert!(decide(&mut t, 1, g, clear()).unwrap().ends);
    let after_decide = reload(&t);
    assert_eq!(outcome(decide(&mut before_decide, 1, g, clear())), ("closed", ""));
    assert_eq!(
        after_decide.check(DEV, &close_id(1), T, g, BOOT, NOW),
        Check::Stored { outcome: "closed".into(), why: String::new() }
    );
    // Crashed after the save, before (or after) the kill: still running
    // after the reload or a restart in place, it's killed again.
    let mut back = after_decide;
    let running = [T.to_owned()];
    assert_eq!(back.resume_kills(&running, NOW), running);
    assert_eq!(back.kills.len(), 1, "kept until it's seen to end");
    // Exited meanwhile, or gone altogether (a cold start): done.
    assert!(back.resume_kills(&[], NOW).is_empty());
    assert!(back.kills.is_empty());
}

#[test]
fn only_the_host_keeps_the_records() {
    let mut t = terminal(&[T]);
    let plugin = Caller { plugin: Some("hal.git".into()), thread: None, cwd: String::new() };
    let thread = Caller { plugin: None, thread: Some("t1".into()), cwd: String::new() };
    for caller in [plugin, thread] {
        for method in [PIN, HOLD, CLOSE, DEVICES, LOCAL_CLOSED] {
            let refused = t.call(method, vec![DEV.into(), T.into()], &caller);
            assert!(refused.unwrap_err().starts_with("Only the host"), "{method}");
        }
    }
    assert!(t.pins.is_empty() && t.holds.is_empty());
}

#[test]
fn membership_words() {
    assert_eq!(Membership::parse("yes"), Membership::Yes);
    assert_eq!(Membership::parse("no"), Membership::No);
    for other in ["unsure", "", "NO", "maybe"] {
        assert_eq!(Membership::parse(other), Membership::Unsure);
    }
}

/// Review should-fix 2: what this build saves still names every pinned
/// terminal in stage 1's `computer_seen`, so an older build parks them
/// (not reaps them); read back here, the field adds no migrated pins.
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
    let saved = Some(t.session());
    let old = util::restore::<StageOne>(saved.clone()).unwrap();
    assert_eq!(old.computer_seen, [T.to_owned(), "term-2".to_owned()]);
    assert_eq!(old.tabs.len(), 3);
    // This build: the pins as they were, no migrated pin added.
    let mut back = util::restore::<Terminal>(saved).unwrap();
    back.migrate_seen();
    assert_eq!(back.pins, t.pins);
    assert!(back.computer_seen.is_empty());
}

/// A session store that keeps writes, or refuses them as the host's does
/// past its limit (keeping the last one).
#[derive(Default)]
struct FakeStore {
    refuse: bool,
    kept: Option<String>,
}

impl Store for FakeStore {
    fn keep(&mut self, value: Option<&str>) -> bool {
        if !self.refuse {
            self.kept = value.map(str::to_owned);
        }
        self.kept.as_deref() == value
    }
}

impl FakeStore {
    /// What a crash would bring back.
    fn restored(&self) -> Terminal {
        util::restore::<Terminal>(self.kept.clone()).unwrap()
    }
}

fn decide_saved(
    t: &mut Terminal,
    close: u32,
    generation: u64,
    store: &mut FakeStore,
) -> Result<Option<(Decision, Option<bool>)>, String> {
    let (close, here) = (close_id(close), Here::default());
    t.decide_saved(DEV, &close, T, generation, BOOT, clear(), here, NOW, store)
}

/// M3: a hold is answered, and a decision acknowledged or its shell
/// killed, only once the store has it. A refused save puts memory back
/// as the store has it, so a crash restores just what was acknowledged.
#[test]
fn nothing_is_acknowledged_or_killed_unless_saved() {
    let mut t = terminal(&[T]);
    let mut store = FakeStore::default();
    assert_eq!(t.pin_saved(T, DEV, &mut store), "pinned");
    assert_eq!(t.pin_saved("term-9", DEV, &mut store), "missing");
    // A hold the store refuses: unsaved (not "no room"), none in memory.
    store.refuse = true;
    assert_eq!(t.hold_saved(T, DEV, "ctx", NOW, &mut store), Err(HOLD_UNSAVED));
    assert!(t.holds.is_empty());
    assert_eq!(t.next_generation, 0);
    // Kept: the generation, and a crash brings back the same one.
    store.refuse = false;
    let generation = t.hold_saved(T, DEV, "ctx", NOW, &mut store).unwrap().unwrap();
    assert_eq!(store.restored().holds, t.holds);
    // A rotation refused: the old generation stays, here and after a crash.
    store.refuse = true;
    assert_eq!(t.hold_saved(T, DEV, "ctx2", NOW, &mut store), Err(HOLD_UNSAVED));
    assert_eq!(t.holds[0].generation, generation);
    assert_eq!(store.restored().holds, t.holds);
    // A decision refused: nothing decided, nothing to kill, the shell and
    // its hold still there, so a resend decides again.
    assert_eq!(decide_saved(&mut t, 1, generation, &mut store), Err(UNSAVED.into()));
    assert!(t.tabs.iter().any(|x| x.id == T));
    assert!(t.decided.is_empty() && t.kills.is_empty());
    assert!(pinned(&t, DEV));
    assert_eq!(
        t.check(DEV, &close_id(1), T, generation, BOOT, NOW),
        Check::Hold(generation, "ctx".into())
    );
    // Kept: closed, the kill asked for after the save, which has it.
    store.refuse = false;
    let (decision, ended) = decide_saved(&mut t, 1, generation, &mut store).unwrap().unwrap();
    assert_eq!((decision.outcome, ended), ("closed", Some(false)));
    let back = store.restored();
    assert_eq!(back.kills, t.kills);
    assert_eq!(back.decided, t.decided);
    // A pin the store refuses isn't kept: the host doesn't show the
    // terminal, and its retry is saved (or refused) again.
    let mut t = terminal(&[T]);
    store.refuse = true;
    assert_eq!(t.pin_saved(T, OTHER, &mut store), "unsaved");
    assert!(!pinned(&t, OTHER));
    assert_eq!(t.pin_saved(T, OTHER, &mut store), "unsaved", "a retry isn't taken as saved");
    store.refuse = false;
    assert_eq!(t.pin_saved(T, OTHER, &mut store), "pinned");
    assert!(pinned(&t, OTHER) && store.restored().pins == t.pins);
}

/// Re-review should-fix 5: a refused change undoes only what it touched,
/// from memory: exited terminals (which the saved session leaves out) stay
/// exited.
#[test]
fn a_refused_change_keeps_exited_terminals_exited() {
    let mut t = terminal(&[T, "term-2"]);
    t.tabs[1].exited = Some(Some(0));
    let mut store = FakeStore { refuse: true, ..FakeStore::default() };
    assert_eq!(t.hold_saved(T, DEV, "ctx", NOW, &mut store), Err(HOLD_UNSAVED));
    assert_eq!(t.tabs.len(), 2);
    assert_eq!(t.tabs[1].exited, Some(Some(0)));
}

/// Re-review should-fix 5: this computer's own close of a running shell
/// a computer showed keeps its kill with the save, so a crash before the
/// kill sends it again after the reload.
#[test]
fn a_local_close_journals_its_kill() {
    let mut t = terminal(&[T]);
    t.retain(T);
    let mut store = FakeStore { refuse: true, ..FakeStore::default() };
    let no = Some(Membership::No);
    // Refused: nothing ends, the terminal stays.
    assert_eq!(t.local_close_saved(T, no, false, false, NOW, &mut store), Err(UNSAVED.into()));
    assert!(t.tabs.iter().any(|x| x.id == T) && t.kills.is_empty());
    store.refuse = false;
    assert_eq!(
        t.local_close_saved(T, no, false, false, NOW, &mut store),
        Ok(LocalClose::Ended { exited: false })
    );
    // Crashed before the kill: the saved session has it, sent again.
    let mut back = store.restored();
    assert!(back.tabs.is_empty());
    assert_eq!(back.resume_kills(&[T.to_owned()], NOW), [T.to_owned()]);
}

/// Re-review should-fix 6: a shell only `retained` protects is named in
/// stage 1's `computer_seen` too, so an older build parks it; read back
/// here, it gets no migrated pin.
#[test]
fn retained_shells_are_mirrored_for_an_older_build() {
    let mut t = terminal(&[T]);
    t.retain(T);
    let mut back = util::restore::<Terminal>(Some(t.session())).unwrap();
    assert_eq!(back.computer_seen, [T.to_owned()]);
    back.migrate_seen();
    assert!(back.pins.is_empty(), "no migrated pin");
    assert!(back.protected(T));
}

fn created(create: &str) -> Created {
    Created { device: DEV.into(), create: create.into(), project: "p".into(), cwd: "/repo".into() }
}

/// S3: a computer's running terminal that a close ends keeps its create,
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
    t.pin(T, DEV);
    let mut store = FakeStore::default();
    let generation = t.hold_saved(T, DEV, "ctx", NOW, &mut store).unwrap().unwrap();
    let (_, ended) = decide_saved(&mut t, 1, generation, &mut store).unwrap().unwrap();
    assert_eq!(ended, Some(false), "still running: killed");
    assert!(t.tombstones.is_empty(), "not buried before its exit");
    assert_eq!(t.kills[0].created, Some(created("c0")));
    // Its create is answered `ended`, and still takes its slot.
    assert_eq!(t.create_step(&created("c0"), NOW), CreateStep::Refuse(CREATE_ENDED));
    assert_eq!(t.create_step(&created("new"), NOW), CreateStep::Refuse(CREATE_FULL));
    // And so after a crash.
    let mut back = store.restored();
    assert_eq!(back.create_step(&created("new"), NOW), CreateStep::Refuse(CREATE_FULL));
    // Still running after a reload: killed again, still reserved.
    assert_eq!(back.resume_kills(&[T.to_owned()], NOW), [T.to_owned()]);
    assert!(back.tombstones.is_empty());
    // Gone after a reload: buried then.
    assert!(back.resume_kills(&[], NOW + 5).is_empty());
    assert_eq!(back.tombstones.len(), 1);
    assert_eq!(back.tombstones[0].ended_at, NOW + 5);
    // Its exit seen: buried, the slot free.
    t.end_kill(T, NOW + 7);
    assert!(t.kills.is_empty());
    assert_eq!(t.tombstones.len(), 1);
    assert_eq!(t.tombstones[0].ended_at, NOW + 7);
    assert_eq!(t.create_step(&created("c0"), NOW + 8), CreateStep::Refuse(CREATE_ENDED));
    assert!(matches!(t.create_step(&created("new"), NOW + 8), CreateStep::Spawn(_)));
}

/// Round 3: a pin a create or a restart put in memory (each saved without
/// a check) isn't answered `pinned` until the store has it, so a computer
/// isn't shown a shell that a crash would leave unprotected.
#[test]
fn a_pin_from_a_create_or_restart_is_checked_before_a_mount() {
    let mut store = FakeStore { refuse: true, ..FakeStore::default() };
    // A create: pinned by the creating device, the save refused.
    let mut t = terminal(&[]);
    let made = t.finish_create(T, created("c1"), Ok(T.to_owned()), None);
    assert_eq!(made, Ok(T.to_owned()));
    assert!(pinned(&t, DEV));
    assert_eq!(t.pin_saved(T, DEV, &mut store), "unsaved", "the mount isn't shown");
    assert!(store.kept.is_none(), "a crash now has no pin");
    store.refuse = false;
    assert_eq!(t.pin_saved(T, DEV, &mut store), "pinned");
    assert!(store.restored().pins.iter().any(|p| p.process == T && p.device == DEV));
    // A restart: the pin moves to the new shell, the save refused.
    store.refuse = true;
    t.tabs.push(Term { id: "term-new".into(), cwd: "/repo".into(), ..Term::default() });
    t.move_records(T, "term-new");
    assert_eq!(t.pin_saved("term-new", DEV, &mut store), "unsaved");
    let crashed = store.restored();
    assert!(!crashed.pins.iter().any(|p| p.process == "term-new"), "not saved: not shown");
    store.refuse = false;
    assert_eq!(t.pin_saved("term-new", DEV, &mut store), "pinned");
    assert!(store.restored().pins.iter().any(|p| p.process == "term-new"));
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

/// Astra's regression: a seen, unpinned shell only an archived thread's
/// tab kept in its Back history. The layout keeps publishing it until this
/// parks it and the store has the park; after that, the kept list letting
/// go of it (and any render after) never makes it due.
#[test]
fn a_terminal_only_an_archived_tabs_history_kept_is_parked_not_ended() {
    let mut t = terminal(&["term-1", "term-2"]);
    let mut store = FakeStore::default();
    t.note_shown(&shown_as(&["term-1", "term-2"], &[]));
    // Moved on from in that tab: kept by its Back alone, then the archive
    // (still published while the layout waits).
    let kept = shown_as(&["term-2"], &["term-1"]);
    t.note_shown(&kept);
    t.note_shown(&kept);
    assert!(t.missing.is_empty());
    let mut asked = refs(&["term-1"]);
    asked.push("remote:0123456789abcdef:terminal:x".into());
    assert_eq!(t.park_released_saved(&asked, &names(&["term-2"]), &mut store), asked);
    assert_eq!(store.restored().parked, names(&["term-1"]), "stored before it's answered");
    // The answer: the kept list lets go of it, renders come and go.
    let after = shown_as(&["term-2"], &[]);
    t.note_shown(&after);
    t.note_shown(&after);
    assert!(t.missing.is_empty(), "parked: never missing");
    for round in 0..=t.reap_round {
        assert!(t.due(round, &after).is_empty());
    }
}

/// A refused save acknowledges no park and rolls it back; the retry,
/// parked already in memory or not, saves and checks before answering, and
/// a reload has it.
#[test]
fn a_park_is_answered_only_once_the_store_has_it() {
    let mut t = terminal(&["term-1"]);
    let mut store = FakeStore { refuse: true, ..FakeStore::default() };
    let asked = refs(&["term-1"]);
    assert!(t.park_released_saved(&asked, &[], &mut store).is_empty());
    assert!(t.parked.is_empty(), "rolled back");
    // Parked in memory some other way (ctrl-`), the store still refusing.
    t.parked.push("term-1".into());
    assert!(t.park_released_saved(&asked, &[], &mut store).is_empty(), "already parked: checked");
    store.refuse = false;
    assert_eq!(t.park_released_saved(&asked, &[], &mut store), asked);
    assert_eq!(store.restored().parked, names(&["term-1"]));
}

/// One on screen in the last frame isn't answered: the layout keeps it
/// released. When a later frame has dropped that view, the next ask parks
/// it.
#[test]
fn a_terminal_on_screen_stays_released_until_its_park_is_stored() {
    let mut t = terminal(&["term-1", "term-2"]);
    t.tabs[1].exited = Some(Some(0));
    let mut store = FakeStore::default();
    let asked = refs(&["term-1", "term-2", "gone"]);
    // Ended and gone ones need no park; the shown one waits.
    assert_eq!(
        t.park_released_saved(&asked, &names(&["term-1"]), &mut store),
        refs(&["term-2", "gone"])
    );
    assert!(t.parked.is_empty() && store.kept.is_none(), "nothing to save");
    // Its view went in the next frame; the layout, which kept it
    // published, asks again.
    assert_eq!(t.park_released_saved(&refs(&["term-1"]), &[], &mut store), refs(&["term-1"]));
    assert_eq!(store.restored().parked, names(&["term-1"]));
}
