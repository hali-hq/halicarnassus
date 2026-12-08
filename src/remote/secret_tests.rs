//! Secret requests end to end ([`crate::secrets`]): an agent asks, the
//! phone sees the request in the thread's summary and answers over its
//! connection, the value is stored for the project, and the thread hears
//! only that it was provided. The value (a sentinel) shows up nowhere else.

use std::collections::HashMap;
use std::sync::{Arc, mpsc::Receiver};

use futures::channel::mpsc;
use gpui::{AppContext as _, Entity, TestAppContext};
use hal_remote_proto::{self as proto, Mode, Request, Response};

use super::test_resources::TestPairing;
use super::{Conn, Remote, convert, devices, rich, server};
use crate::app_state::{self, AppState};
use crate::secrets::store::{File, Vault};
use crate::thread::{Thread, ThreadStatus};

const SENTINEL: &str = "s3ntinel-VALUE-9f2c\n line two";
/// A phone that shows requests, and an older one that doesn't.
const NEW: u64 = 1;
const OLD: u64 = 2;

struct Setup {
    app: TestAppContext,
    _state: Entity<AppState>,
    thread: Entity<Thread>,
    id: String,
    vault: Arc<File>,
    dir: std::path::PathBuf,
    out: HashMap<u64, Receiver<server::Out>>,
    _pairing: TestPairing,
}

impl Setup {
    fn new(name: &str) -> Self {
        let app = TestAppContext::single();
        app.executor().allow_parking();
        let dir = std::env::temp_dir().join(format!("hal-secret-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let vault = Arc::new(File::new(dir.join("secrets.json")));
        let pairing = TestPairing(
            super::SHARED
                .devices
                .peek()
                .get_or_insert_with(Default::default)
                .add("Ada's Phone", 0, devices::Kind::Phone)
                .id,
        );
        let mut out = HashMap::new();
        let (state, thread) = app.update(|cx| {
            crate::secrets::use_vault(vault.clone(), cx);
            let state = cx.new(|cx| AppState::new(None, crate::store::Index::default(), cx));
            cx.set_global(app_state::AppStateHandle(state.clone()));
            let thread = state.update(cx, |s, cx| {
                s.start_projectless_with(None, app_state::NewThread::default(), cx)
            });
            // Held in the outbox: no agent starts.
            thread.update(cx, |t, _| t.status = ThreadStatus::Running);
            let (tx, _rx) = mpsc::unbounded();
            let mut remote = Remote::new(tx);
            for (conn, features) in [
                (NEW, vec![proto::Feature::Projectless, proto::Feature::SecretRequests]),
                (OLD, vec![proto::Feature::Projectless]),
            ] {
                let (outbox, rx, _) = server::Outbox::detached();
                out.insert(conn, rx);
                remote.conns.insert(
                    conn,
                    Conn {
                        via: server::Via::Lan,
                        device: pairing.0.clone(),
                        mode: Mode::Full,
                        granted: rich::Granted::of(&features),
                        out: outbox,
                        open: HashMap::new(),
                    },
                );
            }
            cx.set_global(remote);
            (state, thread)
        });
        let id = app.update(|cx| thread.read(cx).id.clone());
        Setup { app, _state: state, thread, id, vault, dir, out, _pairing: pairing }
    }

    /// Run `f` on the app until it's done.
    fn run<T: 'static>(&self, f: impl AsyncFnOnce(&mut gpui::AsyncApp) -> T + 'static) -> T {
        let (done, reply) = std::sync::mpsc::channel();
        self.app
            .spawn(move |mut cx| async move {
                let _ = done.send(f(&mut cx).await);
            })
            .detach();
        for _ in 0..500 {
            self.app.run_until_parked();
            if let Ok(reply) = reply.try_recv() {
                return reply;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!("no answer")
    }

    fn ask(&self, name: &str, replace: bool) -> Result<String, String> {
        let (thread, name, cwd) = (self.id.clone(), name.to_owned(), self.dir.clone());
        self.run(async move |cx| {
            crate::secrets::ask(&thread, &name, "the deploy needs it", replace, &cwd, cx).await
        })
    }

    fn get(&self, name: &str) -> Result<String, String> {
        let (thread, name, cwd) = (self.id.clone(), name.to_owned(), self.dir.clone());
        self.run(async move |cx| crate::secrets::get(Some(&thread), &name, &cwd, cx).await)
    }

    /// `request` from the phone, through the wire's JSON.
    fn phone(&self, request: Request) -> Result<Response, String> {
        let message = proto::ClientMessage { id: 9, request };
        let text = serde_json::to_string(&message).unwrap();
        let request = serde_json::from_str::<proto::ClientMessage>(&text).unwrap().request;
        self.run(async move |cx| super::answer(NEW, request, &server::Permit::detached(), cx).await)
    }

    /// Everything connection `conn` was sent since last asked, as JSON text.
    fn sent(&self, conn: u64) -> Vec<String> {
        self.out[&conn]
            .try_iter()
            .filter_map(|out| match out {
                server::Out::Message(text, _) => Some(text),
                _ => None,
            })
            .collect()
    }

    fn summary(&self) -> proto::ThreadSummary {
        self.app.update(|cx| {
            let catalog = crate::agent::plugins::catalog();
            convert::thread_summary(&self.id, &catalog, cx).unwrap()
        })
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn a_phone_answers_and_the_value_goes_only_to_the_store() {
    let setup = Setup::new("answer");
    let said = setup.ask("API_TOKEN", false).unwrap();
    assert!(said.starts_with("pending"), "{said}");
    // Asking again keeps the one card.
    assert!(setup.ask("API_TOKEN", false).unwrap().starts_with("pending"));
    let summary = setup.summary();
    assert!(summary.needs_input, "an open request waits on the user");
    let requests = summary.secret_requests;
    assert_eq!(requests.len(), 1);
    assert_eq!(
        (requests[0].name.as_str(), requests[0].why.as_str()),
        ("API_TOKEN", "the deploy needs it")
    );
    // Fixed alerts: never the name or the reason.
    let alerts = |conn| -> Vec<String> {
        setup.sent(conn).into_iter().filter(|m| m.contains("\"notify\"")).collect()
    };
    let new = alerts(NEW);
    assert_eq!(new.len(), 1, "{new:?}");
    assert!(new[0].contains("\"body\":\"Secret requested\""), "{new:?}");
    assert!(!new[0].contains("API_TOKEN") && !new[0].contains("deploy"), "{new:?}");
    let old = alerts(OLD);
    assert!(old[0].contains("Update the app"), "{old:?}");
    // The agent ends its turn, as it was told to: the alert stays the same.
    let finished = app_state::AppEvent::TurnFinished(setup.id.clone());
    setup.app.update(|cx| super::notify(&finished, cx));
    let new = alerts(NEW);
    assert!(new.len() == 1 && new[0].contains("\"body\":\"Secret requested\""), "{new:?}");
    assert!(alerts(OLD)[0].contains("Update the app"));
    // The desktop's card reads the channel.
    let card = setup
        .app
        .update(|cx| crate::plugins::channels::published(crate::secrets::CHANNEL, None, cx));
    assert_eq!(card.len(), 1);

    let id = requests[0].id.clone();
    let answer = |value: Option<&str>| Request::AnswerSecret {
        thread: setup.id.clone(),
        secret: id.clone(),
        value: value.map(|v| proto::SecretValue(v.to_owned())),
    };
    assert_eq!(setup.phone(answer(Some(SENTINEL))), Ok(Response::Done));
    assert_eq!(
        setup.phone(answer(Some("again"))).unwrap_err(),
        "This request was already answered."
    );
    assert_eq!(setup.vault.get("", "API_TOKEN").unwrap().as_deref(), Some(SENTINEL));
    assert_eq!(setup.get("API_TOKEN").as_deref(), Ok(SENTINEL), "exactly the bytes");
    assert!(setup.summary().secret_requests.is_empty());
    assert!(!setup.summary().needs_input, "provided: no longer waiting");
    let said = setup.ask("API_TOKEN", false).unwrap();
    assert!(said.starts_with("exists"), "{said}");

    // The thread hears it was provided, and nothing else has the value.
    let outbox = setup.app.update(|cx| setup.thread.read(cx).outbox.clone());
    assert_eq!(outbox.len(), 1);
    assert!(outbox[0].text.starts_with("API_TOKEN provided."), "{}", outbox[0].text);
    let mut seen = vec![
        serde_json::to_string(&outbox).unwrap(),
        serde_json::to_string(&setup.summary()).unwrap(),
        format!("{:?}", answer(Some(SENTINEL))),
    ];
    seen.extend(setup.sent(NEW));
    seen.extend(setup.sent(OLD));
    seen.extend(setup.app.update(|cx| {
        crate::plugins::channels::published(crate::secrets::CHANNEL, None, cx)
            .into_iter()
            .map(|v| v.value)
    }));
    seen.extend(crate::log::lines(None, 0, usize::MAX).into_iter().map(|l| l.text));
    seen.extend(setup.app.update(|cx| {
        crate::plugins::channels::published(crate::secrets::NAMES_CHANNEL, None, cx)
            .into_iter()
            .map(|v| v.value)
    }));
    for text in seen {
        assert!(!text.contains("s3ntinel"), "the value leaked: {text}");
    }

    // Storing it listed its name for the Secrets panel. Deleting it there:
    // the agent's `get` says it's missing, and asking works again.
    let names = |setup: &Setup| {
        setup.app.update(|cx| {
            crate::plugins::channels::published(crate::secrets::NAMES_CHANNEL, None, cx)
                .into_iter()
                .find(|v| v.key.is_empty())
                .map(|v| {
                    serde_json::from_str::<serde_json::Value>(&v.value).unwrap()["names"].clone()
                })
        })
    };
    assert_eq!(names(&setup), Some(serde_json::json!(["API_TOKEN"])));
    setup.run(async |cx| crate::secrets::delete(String::new(), "API_TOKEN".into(), cx).await);
    assert_eq!(names(&setup), Some(serde_json::json!([])));
    assert!(setup.get("API_TOKEN").unwrap_err().starts_with("No secret API_TOKEN"));
    assert!(setup.ask("API_TOKEN", false).unwrap().starts_with("pending"));
}

#[test]
fn declining_stores_nothing_and_replace_asks_for_a_new_value() {
    let setup = Setup::new("decline");
    setup.vault.add("", "KEY", "old").unwrap();
    assert!(setup.ask("KEY", false).unwrap().starts_with("exists"));
    assert!(setup.ask("KEY", true).unwrap().starts_with("pending"));
    let id = setup.summary().secret_requests[0].id.clone();
    let request = |value: Option<&str>| Request::AnswerSecret {
        thread: setup.id.clone(),
        secret: id.clone(),
        value: value.map(|v| proto::SecretValue(v.to_owned())),
    };
    assert!(setup.summary().needs_input);
    assert_eq!(setup.phone(request(None)), Ok(Response::Done));
    assert!(!setup.summary().needs_input, "declined: no longer waiting");
    assert_eq!(setup.get("KEY").as_deref(), Ok("old"), "declining keeps the old one");
    let outbox = setup.app.update(|cx| setup.thread.read(cx).outbox.clone());
    assert_eq!(outbox.last().unwrap().text, "KEY declined.");
    // Replaced.
    assert!(setup.ask("KEY", true).unwrap().starts_with("pending"));
    let id = setup.summary().secret_requests[0].id.clone();
    let request = Request::AnswerSecret {
        thread: setup.id.clone(),
        secret: id,
        value: Some(proto::SecretValue("new".into())),
    };
    assert_eq!(setup.phone(request), Ok(Response::Done));
    assert_eq!(setup.get("KEY").as_deref(), Ok("new"));
}

#[test]
fn a_failed_store_leaves_the_request_open() {
    let setup = Setup::new("fail");
    assert!(setup.ask("KEY", false).unwrap().starts_with("pending"));
    let id = setup.summary().secret_requests[0].id.clone();
    // A damaged file can't be written.
    std::fs::write(setup.dir.join("secrets.json"), "{").unwrap();
    let request = Request::AnswerSecret {
        thread: setup.id.clone(),
        secret: id,
        value: Some(proto::SecretValue(SENTINEL.into())),
    };
    let err = setup.phone(request.clone()).unwrap_err();
    assert!(err.starts_with("The secrets file is damaged at line 1"), "{err}");
    assert!(!err.contains(SENTINEL), "the value never shows");
    // A Mac answering it (`computers::actions::answer_secret`) shows the
    // client's error for that refusal: the same text.
    let refused = hal_remote_client::Error::Host { reason: err.clone() };
    assert_eq!(refused.to_string(), err);
    assert_eq!(setup.summary().secret_requests.len(), 1);
    assert!(setup.summary().needs_input, "still open, still waiting");
    std::fs::remove_file(setup.dir.join("secrets.json")).unwrap();
    assert_eq!(setup.phone(request), Ok(Response::Done));
    assert!(!setup.summary().needs_input);
}

#[test]
fn a_value_stored_meanwhile_counts_as_provided_and_stays() {
    let setup = Setup::new("meanwhile");
    assert!(setup.ask("KEY", false).unwrap().starts_with("pending"));
    let id = setup.summary().secret_requests[0].id.clone();
    // Another thread of the project was answered first.
    setup.vault.add("", "KEY", "first").unwrap();
    let request = Request::AnswerSecret {
        thread: setup.id.clone(),
        secret: id,
        value: Some(proto::SecretValue("second".into())),
    };
    assert_eq!(setup.phone(request), Ok(Response::Done));
    assert_eq!(setup.get("KEY").as_deref(), Ok("first"));
    let outbox = setup.app.update(|cx| setup.thread.read(cx).outbox.clone());
    assert!(outbox.last().unwrap().text.starts_with("KEY provided."));
    assert!(!setup.summary().needs_input);
}

/// Archived or deleted with a request open: the request, its card and its
/// box go with the thread.
fn put_away(archive: bool) {
    let setup = Setup::new(if archive { "archive" } else { "delete" });
    assert!(setup.ask("KEY", false).unwrap().starts_with("pending"));
    let id = setup.summary().secret_requests[0].id.clone();
    setup.app.update(|cx| crate::secrets::editor::open(&id, cx));
    let shown = |cx: &gpui::App| crate::secrets::editor::shown(cx).is_some();
    assert!(setup.app.update(|cx| shown(cx)));
    let thread = setup.id.clone();
    setup.app.update(|cx| {
        let state = app_state::get(cx);
        if archive {
            state.update(cx, |s, cx| s.archive_thread(&thread, cx)).unwrap();
        } else {
            state.update(cx, |s, cx| s.delete_thread(&thread, cx));
        }
    });
    setup.app.run_until_parked();
    setup.app.update(|cx| {
        assert!(crate::secrets::requests_for(&thread, cx).is_empty());
        assert!(crate::plugins::channels::published(crate::secrets::CHANNEL, None, cx).is_empty());
        assert!(!shown(cx), "its box closed");
    });
}

#[test]
fn archiving_a_thread_drops_its_requests() {
    put_away(true);
}

#[test]
fn deleting_a_thread_drops_its_requests() {
    put_away(false);
}

/// A paired computer's Mac shows this computer's Secrets panel (a desktop
/// view mounted over the link). Its Delete reaches this computer's store,
/// and the names it shows are published again.
#[test]
fn a_paired_computers_view_deletes_here() {
    use crate::plugins::registry::{MountContext, PhoneOrigin, RemoteOrigin};
    let setup = Setup::new("mounted");
    setup.vault.add("/a", "TOKEN", SENTINEL).unwrap();
    setup.vault.add("/a", "OTHER", "x").unwrap();
    setup.run(async |cx| crate::secrets::list("/a".into(), None, cx).await);
    let published = |setup: &Setup| {
        setup.app.update(|cx| {
            crate::plugins::channels::published(crate::secrets::NAMES_CHANNEL, None, cx)
                .into_iter()
                .find(|v| v.key == "/a")
                .map(|v| serde_json::from_str::<serde_json::Value>(&v.value).unwrap())
                .unwrap()
        })
    };
    let before = published(&setup);
    setup.app.update(|cx| {
        cx.set_global(crate::plugins::config::UiConfig::default());
        cx.set_global(crate::plugins::registry::PluginRegistry::default());
        super::views::init(cx);
        super::views::test_mount(NEW, 5, true, cx);
    });
    let origin = RemoteOrigin {
        origin: PhoneOrigin { conn: NEW, view: 5 },
        mount: Some(MountContext {
            view_id: 1005,
            project: Some("/a".into()),
            thread: None,
            focused: true,
            keybindings: Arc::default(),
        }),
    };
    let delete = crate::plugins::runtime::Effect::CallPlugin(
        crate::secrets::HOST_TARGET.into(),
        "secrets-delete".into(),
        vec!["/a".into(), "TOKEN".into()],
    );
    setup.app.update(|cx| {
        crate::plugins::registry::test_remote_effects("hal.secrets", origin, vec![delete], cx);
    });
    setup.run(async |_| {});
    assert_eq!(setup.vault.get("/a", "TOKEN").unwrap(), None);
    assert_eq!(setup.vault.get("/a", "OTHER").unwrap().as_deref(), Some("x"));
    let after = published(&setup);
    assert_eq!(after["names"], serde_json::json!(["OTHER"]));
    assert_ne!(before["revision"], after["revision"], "published again");
}
