//! The computers' lifecycle: pairing, keys kept and lost, a locked
//! Keychain, forgetting while a key is being written, refusals.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Mutex,
};

use crate::computers::panels::Session;
use hal_remote_client::{Connection, Options, Secret, ServerPaths};
use hal_remote_proto as proto;

use super::*;
use crate::computers::secrets::{Fake, Key, SecretError};

const ID: &str = "0123456789abcdef";
const DIGITS: &str = "123 456";

/// What a fake link was asked and has to give.
#[derive(Default)]
struct Wire {
    session: RefCell<Option<Session>>,
    runs: Cell<u32>,
    shut: Cell<bool>,
}

struct FakeLink(Rc<Wire>);

impl Link for FakeLink {
    fn run(&self, change: Change) {
        self.0.runs.set(self.0.runs.get() + 1);
        let mut session = self.0.session.borrow_mut();
        let session = session.get_or_insert_with(|| {
            let options = Options {
                device_name: "test".into(),
                mode: proto::Mode::Full,
                hosts: proto::Hosts::Any,
                features: Vec::new(),
            };
            Session::new(options, crate::computers::panels::Desktop::default())
        });
        change(session);
    }

    fn shut(&self) {
        self.0.shut.set(true);
    }
}

/// The model, the links it made (in order), and fake stores.
struct World {
    model: Computers,
    links: Vec<(LinkId, Rc<Wire>)>,
    secrets: Fake,
    shelf: MemShelf,
}

#[derive(Default)]
struct MemShelf {
    saved: Mutex<Vec<Saved>>,
    fail: Mutex<bool>,
}

impl Shelf for MemShelf {
    fn put(&self, saved: &Saved) -> Result<(), String> {
        if *self.fail.lock().unwrap() {
            return Err("disk full".into());
        }
        let mut all = self.saved.lock().unwrap();
        all.retain(|s| s.id != saved.id);
        all.push(saved.clone());
        Ok(())
    }

    fn remove(&self, server: &str) -> Result<(), String> {
        self.saved.lock().unwrap().retain(|s| s.id != server);
        Ok(())
    }
}

fn saved(id: &str) -> Saved {
    Saved {
        id: id.into(),
        name: "Server".into(),
        renamed: false,
        initials: None,
        tailnet: Some("server.tail.ts.net:47443".into()),
        lan: None,
        paired_at: 1,
    }
}

fn key(token: &str) -> Key {
    Key { device_id: "dev".into(), token: Secret::new(token.into()) }
}

fn link_text(id: &str) -> String {
    format!("HAL-PAIR-3 id={id} code={} ts=server.tail.ts.net:47443", "a".repeat(32))
}

impl World {
    fn new(saved: Vec<Saved>) -> Self {
        World {
            model: Computers::load(saved),
            links: Vec::new(),
            secrets: Fake::default(),
            shelf: MemShelf::default(),
        }
    }

    fn maker(links: &mut Vec<(LinkId, Rc<Wire>)>) -> impl FnMut(LinkId) -> Box<dyn Link> + '_ {
        move |id| {
            let wire = Rc::new(Wire::default());
            links.push((id, wire.clone()));
            Box::new(FakeLink(wire))
        }
    }

    /// Run every queued job, and what they lead to, to the end.
    fn settle(&mut self) {
        loop {
            let jobs = self.model.take_jobs();
            if jobs.is_empty() {
                return;
            }
            for job in jobs {
                if let Some(done) = run_job(job, &self.secrets, &self.shelf, &|_| {}) {
                    self.model.done(done, &mut Self::maker(&mut self.links));
                }
            }
        }
    }

    fn act(&mut self, action: Action) -> Result<String, String> {
        self.model.act(action, proto::Hosts::Any, &mut Self::maker(&mut self.links))
    }

    /// Link `n` (in the order made) says `connection` (and `out`).
    fn say(&mut self, n: usize, connection: Option<Connection>, out: Vec<Out>) {
        let (id, _) = self.links[n];
        let changes = hal_remote_client::Changes { connection, ..Default::default() };
        self.model.drained(id, Drained { changes, out, counts: (2, 7), ..Drained::default() });
    }

    fn state(&self, pairing: bool) -> State {
        let listed = self.model.list();
        listed.into_iter().find(|c| c.id == ID && c.pairing == pairing).expect("listed").state
    }

    fn paired_out(token: &str) -> Out {
        Out::Paired {
            paths: ServerPaths {
                server_id: ID.into(),
                tailnet: Some("server.tail.ts.net:47443".into()),
                lan: Some("192.168.1.9:47442".into()),
            },
            device_id: "dev".into(),
            token: Secret::new(token.into()),
            host_name: "Build box\n".into(),
        }
    }

    fn connected() -> Option<Connection> {
        Some(Connection::Connected { host_name: "Build box".into(), host_version: "1".into() })
    }

    /// Pair from scratch: add, compare, confirm, welcome, keep.
    fn pair(&mut self, token: &str) {
        self.act(Action::Add(link_text(ID))).unwrap();
        let n = self.links.len() - 1;
        let comparing = Connection::Pairing { code: DIGITS.into(), confirmed: false };
        self.say(n, Some(comparing), Vec::new());
        self.act(Action::Confirm { server: ID.into(), digits: DIGITS.into(), matches: true })
            .unwrap();
        self.say(n, Self::connected(), vec![Self::paired_out(token)]);
        self.settle();
    }
}

#[test]
fn pairing_keeps_the_key_and_the_entry_then_connects() {
    let mut w = World::new(Vec::new());
    w.act(Action::Add(link_text(ID))).unwrap();
    assert_eq!(w.state(true), State::Connecting);
    assert_eq!(w.model.list()[0].name, "server", "named after its Tailscale name until it says");
    w.say(0, Some(Connection::Pairing { code: DIGITS.into(), confirmed: false }), Vec::new());
    assert_eq!(w.state(true), State::Comparing { digits: DIGITS.into(), confirmed: false });
    // Other digits than the ones shown: refused, nothing answered.
    let runs = w.links[0].1.runs.get();
    let wrong = Action::Confirm { server: ID.into(), digits: "000 000".into(), matches: true };
    assert!(w.act(wrong).is_err());
    assert_eq!(w.links[0].1.runs.get(), runs);
    w.act(Action::Confirm { server: ID.into(), digits: DIGITS.into(), matches: true }).unwrap();
    assert_eq!(w.links[0].1.runs.get(), runs + 1);
    w.say(0, World::connected(), vec![World::paired_out("t1")]);
    // While the key is written: still a pairing, and it can't be cancelled.
    assert!(matches!(w.state(true), State::Comparing { confirmed: true, .. }));
    assert!(w.act(Action::Cancel(ID.into())).is_err());
    w.settle();
    let listed = w.model.list();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].state, State::Connected);
    assert!(!listed[0].pairing);
    assert_eq!(listed[0].name, "Build box", "its name, on one line");
    assert_eq!((listed[0].projects, listed[0].threads), (2, 7));
    assert_eq!(w.secrets.keys.lock().unwrap().get(ID), Some(&key("t1")));
    let kept = w.shelf.saved.lock().unwrap().clone();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].lan.as_deref(), Some("192.168.1.9:47442"));
    assert!(!w.links[0].1.shut.get(), "the pairing's link is the computer's now");
}

#[test]
fn nothing_secret_reaches_settings() {
    let mut w = World::new(Vec::new());
    w.pair("tok-secret");
    let json = serde_json::to_string(&*w.shelf.saved.lock().unwrap()).unwrap();
    assert!(!json.contains("tok-secret") && !json.contains(&"a".repeat(32)), "{json}");
}

#[test]
fn digits_that_differ_stop_the_pairing() {
    let mut w = World::new(Vec::new());
    w.act(Action::Add(link_text(ID))).unwrap();
    w.say(0, Some(Connection::Pairing { code: DIGITS.into(), confirmed: false }), Vec::new());
    w.act(Action::Confirm { server: ID.into(), digits: DIGITS.into(), matches: false }).unwrap();
    let refused = Connection::Refused { message: hal_remote_client::PAIRING_CANCELLED.into() };
    w.say(0, Some(refused), Vec::new());
    assert!(matches!(w.state(true), State::Unpaired { .. }));
    assert!(w.links[0].1.shut.get());
    // Dismissed.
    w.act(Action::Cancel(ID.into())).unwrap();
    assert!(w.model.list().is_empty());
    assert!(w.model.take_jobs().is_empty(), "nothing was kept, nothing to delete");
}

#[test]
fn a_link_that_isnt_one_is_refused_and_never_echoed() {
    let mut w = World::new(Vec::new());
    let secret = format!("HAL-PAIR-3 id=nope code={}", "b".repeat(32));
    let err = w.act(Action::Add(secret)).unwrap_err();
    assert!(!err.contains(&"b".repeat(32)));
    let debug = format!("{:?}", Action::Add(link_text(ID)));
    assert!(!debug.contains(&"a".repeat(32)), "{debug}");
    assert!(w.model.list().is_empty());
}

#[test]
fn a_saved_computer_loads_its_key_and_connects() {
    let mut w = World::new(vec![saved(ID)]);
    w.secrets.keys.lock().unwrap().insert(ID.into(), key("t"));
    assert_eq!(w.state(false), State::Loading);
    w.settle();
    assert_eq!(w.links.len(), 1);
    assert_eq!(w.state(false), State::Connecting);
}

#[test]
fn a_missing_key_asks_for_pairing_again() {
    // The entry was saved but its key wasn't (or was deleted).
    let mut w = World::new(vec![saved(ID)]);
    w.settle();
    assert!(matches!(w.state(false), State::Unpaired { .. }));
    assert!(w.links.is_empty());
}

#[test]
fn a_locked_keychain_waits_and_is_tried_again() {
    let mut w = World::new(vec![saved(ID)]);
    w.secrets.keys.lock().unwrap().insert(ID.into(), key("t"));
    *w.secrets.fail.lock().unwrap() = Some(SecretError::Locked);
    w.settle();
    assert!(matches!(w.state(false), State::Offline { retrying: false, .. }));
    assert!(w.links.is_empty());
    *w.secrets.fail.lock().unwrap() = None;
    // The network changing tries again (as does `retry`).
    w.model.network_changed(true, false);
    w.settle();
    assert_eq!(w.state(false), State::Connecting);
    assert_eq!(w.links.len(), 1);
}

#[test]
fn an_unauthenticated_refusal_keeps_the_key() {
    let mut w = World::new(vec![saved(ID)]);
    w.secrets.keys.lock().unwrap().insert(ID.into(), key("t"));
    w.settle();
    let refusal = Connection::Waiting {
        attempt: 1,
        retry_in_ms: 500,
        error: "The Mac said it doesn't know this phone. If you removed it in the Mac's \
                Settings → Remote, pair it again."
            .into(),
        unknown_device: true,
    };
    w.say(0, Some(refusal), Vec::new());
    let State::Offline { note, retrying, unknown } = w.state(false) else { panic!() };
    assert!(retrying && unknown);
    assert!(!note.contains("Mac") && !note.contains("phone"), "{note}");
    w.settle();
    assert!(w.secrets.keys.lock().unwrap().contains_key(ID), "the key stays");
    assert!(!w.links[0].1.shut.get());
}

#[test]
fn an_authenticated_refusal_stops_but_keeps_the_key() {
    let mut w = World::new(vec![saved(ID)]);
    w.secrets.keys.lock().unwrap().insert(ID.into(), key("t"));
    w.settle();
    w.say(0, Some(Connection::Refused { message: "nope".into() }), Vec::new());
    assert!(matches!(w.state(false), State::Offline { retrying: false, .. }));
    w.settle();
    assert!(w.secrets.keys.lock().unwrap().contains_key(ID));
}

#[test]
fn forgetting_while_the_key_is_written_deletes_it_after() {
    let mut w = World::new(Vec::new());
    w.act(Action::Add(link_text(ID))).unwrap();
    w.say(0, Some(Connection::Pairing { code: DIGITS.into(), confirmed: false }), Vec::new());
    w.act(Action::Confirm { server: ID.into(), digits: DIGITS.into(), matches: true }).unwrap();
    w.say(0, World::connected(), vec![World::paired_out("t1")]);
    // The key's job is queued; the user forgets before it ran.
    w.act(Action::Forget(ID.into())).unwrap();
    assert!(w.links[0].1.shut.get());
    w.settle();
    assert!(w.model.list().is_empty());
    assert!(w.secrets.keys.lock().unwrap().is_empty(), "written, then deleted");
    assert!(w.shelf.saved.lock().unwrap().is_empty());
}

#[test]
fn a_late_callback_from_a_forgotten_link_changes_nothing() {
    let mut w = World::new(vec![saved(ID)]);
    w.secrets.keys.lock().unwrap().insert(ID.into(), key("t"));
    w.settle();
    let (old, _) = w.links[0];
    w.act(Action::Forget(ID.into())).unwrap();
    w.model.drained(old, Drained { out: vec![World::paired_out("x")], ..Drained::default() });
    assert!(w.model.list().is_empty());
    w.settle();
    assert!(w.secrets.keys.lock().unwrap().is_empty());
}

#[test]
fn pairing_again_replaces_the_key_and_keeps_the_users_name() {
    let mut w = World::new(vec![saved(ID)]);
    w.secrets.keys.lock().unwrap().insert(ID.into(), key("old"));
    w.settle();
    w.act(Action::Rename { server: ID.into(), name: "  My\tbox ".into(), initials: None }).unwrap();
    w.settle();
    assert_eq!(w.model.list()[0].name, "My box");
    w.pair("new");
    let listed = w.model.list();
    assert_eq!(listed.len(), 1, "one entry once it's kept");
    assert_eq!(listed[0].name, "My box");
    assert!(w.links[0].1.shut.get(), "the old link went");
    assert!(!w.links[1].1.shut.get());
    assert_eq!(w.secrets.keys.lock().unwrap().get(ID), Some(&key("new")));
    assert!(w.shelf.saved.lock().unwrap()[0].renamed);
}

#[test]
fn a_key_that_cant_be_kept_fails_the_pairing_and_leaves_nothing() {
    let mut w = World::new(Vec::new());
    *w.secrets.fail.lock().unwrap() = Some(SecretError::Failed("Keychain says no".into()));
    w.act(Action::Add(link_text(ID))).unwrap();
    w.say(0, Some(Connection::Pairing { code: DIGITS.into(), confirmed: false }), Vec::new());
    w.act(Action::Confirm { server: ID.into(), digits: DIGITS.into(), matches: true }).unwrap();
    w.say(0, World::connected(), vec![World::paired_out("t1")]);
    w.settle();
    let State::Unpaired { note } = w.state(true) else { panic!("{:?}", w.state(true)) };
    assert!(note.contains("Keychain says no"), "{note}");
    assert!(w.links[0].1.shut.get());
    assert!(w.shelf.saved.lock().unwrap().is_empty());
}

#[test]
fn the_entry_not_saving_still_pairs_for_now() {
    let mut w = World::new(Vec::new());
    *w.shelf.fail.lock().unwrap() = true;
    w.pair("t1");
    assert_eq!(w.state(false), State::Connected);
    assert!(w.secrets.keys.lock().unwrap().contains_key(ID));
}

#[test]
fn a_pairing_is_named_after_its_address_until_it_says() {
    let named =
        |link: &str| provisional_name(&proto::PairingLink::parse(link, proto::Hosts::Any).unwrap());
    let code = "a".repeat(32);
    assert_eq!(named(&format!("HAL-PAIR-3 id={ID} code={code} ts=box.tail.ts.net:1")), "box");
    assert_eq!(named(&format!("HAL-PAIR-3 id={ID} code={code} ts=127.0.0.1:47555")), "127.0.0.1");
    assert_eq!(
        named(&format!("HAL-PAIR-3 id={ID} code={code} lan=192.168.1.4:47442")),
        "192.168.1.4"
    );
}

#[test]
fn a_bad_id_in_settings_is_skipped() {
    let w = World::new(vec![saved("not-an-id"), saved(ID), saved(ID)]);
    assert_eq!(w.model.list().len(), 1);
}

#[test]
fn renaming_needs_a_name_and_a_computer() {
    let mut w = World::new(vec![saved(ID)]);
    assert!(
        w.act(Action::Rename { server: ID.into(), name: " \n ".into(), initials: None }).is_err()
    );
    assert!(
        w.act(Action::Rename {
            server: "ffffffffffffffff".into(),
            name: "x".into(),
            initials: None
        })
        .is_err()
    );
    let long = "x".repeat(200);
    w.act(Action::Rename { server: ID.into(), name: long, initials: None }).unwrap();
    assert_eq!(w.model.list()[0].name.chars().count(), 64);
}

#[test]
fn initials_can_be_changed_or_cleared_without_renaming_the_computer() {
    let old: Saved =
        serde_json::from_value(serde_json::json!({"id": ID, "name": "Build Mac"})).unwrap();
    assert_eq!(old.initials, None);
    let mut w = World::new(vec![old]);
    let edit = |initials: &str| Action::Rename {
        server: ID.into(),
        name: "Build Mac".into(),
        initials: Some(initials.into()),
    };
    assert!(w.act(edit("ABC")).is_err());
    assert!(w.act(edit("A B")).is_err());
    assert!(w.act(edit("🚀")).is_err());
    assert!(w.act(edit("\u{200B}")).is_err());
    assert!(w.act(edit("a\u{200D}")).is_err());
    assert!(w.act(edit("1\u{FE0F}\u{20E3}")).is_err());
    w.act(edit("e\u{301}a")).unwrap();
    assert_eq!(w.model.list()[0].initials.as_deref(), Some("e\u{301}a"));
    w.act(edit("  Ω7  ")).unwrap();
    w.settle();
    let saved = w.shelf.saved.lock().unwrap()[0].clone();
    assert_eq!(saved.initials.as_deref(), Some("Ω7"));
    assert!(!saved.renamed);
    w.act(Action::Rename { server: ID.into(), name: "Build box".into(), initials: None }).unwrap();
    assert_eq!(w.model.list()[0].initials.as_deref(), Some("Ω7"));
    w.act(Action::Rename {
        server: ID.into(),
        name: "Build box".into(),
        initials: Some(String::new()),
    })
    .unwrap();
    w.settle();
    assert_eq!(w.shelf.saved.lock().unwrap()[0].initials, None);
}

#[test]
fn loading_clears_bad_initials_and_keeps_decomposed_letters() {
    for bad in ["", "  ", "ABC", "🚀", "\u{200B}", "a\u{200D}", "A B"] {
        let mut entry = saved(ID);
        entry.initials = Some(bad.into());
        assert_eq!(Computers::load(vec![entry]).list()[0].initials, None, "{bad:?}");
    }

    let mut entry = saved(ID);
    entry.initials = Some("e\u{301}a".into());
    assert_eq!(Computers::load(vec![entry]).list()[0].initials.as_deref(), Some("e\u{301}a"),);
}

#[test]
fn an_entry_settings_cant_keep_says_so_until_a_save_works() {
    let mut w = World::new(Vec::new());
    *w.shelf.fail.lock().unwrap() = true;
    w.pair("t1");
    let listed = &w.model.list()[0];
    assert_eq!(listed.state, State::Connected);
    assert!(listed.problem.as_deref().is_some_and(|p| p.contains("disk full")));
    *w.shelf.fail.lock().unwrap() = false;
    w.act(Action::Rename { server: ID.into(), name: "Box".into(), initials: None }).unwrap();
    w.settle();
    assert_eq!(w.model.list()[0].problem, None);
    assert_eq!(w.shelf.saved.lock().unwrap().len(), 1);
}

#[test]
fn the_old_entry_doesnt_save_over_a_pairing_being_kept() {
    let mut w = World::new(vec![saved(ID)]);
    w.secrets.keys.lock().unwrap().insert(ID.into(), key("old"));
    w.settle();
    w.act(Action::Add(link_text(ID))).unwrap();
    w.say(1, Some(Connection::Pairing { code: DIGITS.into(), confirmed: false }), Vec::new());
    w.act(Action::Confirm { server: ID.into(), digits: DIGITS.into(), matches: true }).unwrap();
    w.say(1, World::connected(), vec![World::paired_out("new")]);
    // The old link reports new paths while the new key is being kept.
    let paths = ServerPaths { server_id: ID.into(), tailnet: None, lan: Some("10.0.0.9:1".into()) };
    w.say(0, None, vec![Out::PathsChanged(paths)]);
    let jobs = w.model.take_jobs();
    assert!(jobs.iter().all(|job| !matches!(job, Job::Save { .. })), "{jobs:?}");
    w.act(Action::Rename {
        server: ID.into(),
        name: "Build Mac".into(),
        initials: Some("BM".into()),
    })
    .unwrap();
    assert!(w.model.take_jobs().is_empty());
    for job in jobs {
        if let Some(done) = run_job(job, &w.secrets, &w.shelf, &|_| {}) {
            w.model.done(done, &mut World::maker(&mut w.links));
        }
    }
    w.settle();
    assert_eq!(w.model.list()[0].initials.as_deref(), Some("BM"));
    assert_eq!(w.shelf.saved.lock().unwrap()[0].initials.as_deref(), Some("BM"));
}

/// Only a completed pairing counts as one (#420): a link made from the kept
/// key, at launch or after a reconnect, is the same pairing.
#[test]
fn only_a_completed_pairing_says_it_was_paired_again() {
    let mut w = World::new(vec![saved(ID)]);
    w.secrets.keys.lock().unwrap().insert(ID.into(), key("old"));
    w.settle();
    assert_eq!(w.model.take_relinked(), vec![ID.to_owned()]);
    assert!(w.model.take_repaired().is_empty(), "loaded, not paired");
    // The link drops and comes back: the same pairing.
    w.say(0, Some(Connection::Unreachable { reason: "gone".into() }), Vec::new());
    w.say(0, World::connected(), Vec::new());
    assert!(w.model.take_repaired().is_empty());
    // Paired again over it.
    w.pair("new");
    assert_eq!(w.model.take_repaired(), vec![ID.to_owned()]);
    // Forgotten, then paired again.
    w.act(Action::Forget(ID.into())).unwrap();
    w.settle();
    w.pair("newer");
    assert_eq!(w.model.take_repaired(), vec![ID.to_owned()]);
    assert!(w.model.take_repaired().is_empty(), "said once");
}
