//! A new thread another computer starts here as a role of this computer's
//! Orchestrator plugin ([`proto::NewThread::role`]), end to end through
//! `answer`: the role is resolved before anything is made, its model,
//! effort and account are taken together, its prompt and record are in
//! place before the first message goes, and a refusal leaves nothing.

use std::cell::RefCell;
use std::rc::Rc;

use futures::channel::mpsc;
use gpui::{AppContext as _, Entity, TestAppContext};
use hal_remote_proto::{self as proto, Mode, Request, Response};

use super::test_resources::{TempProject, TestPairing};
use super::{Conn, Remote, devices, rich, server};
use crate::app_state::{self, AppState};
use crate::plugins::cli_thread::tests::FAKE_ORCHESTRATOR;

/// A computer that asked for roles (1) and one built before them (2).
struct Setup {
    app: TestAppContext,
    state: Entity<AppState>,
    project: TempProject,
    /// Unpaired when dropped.
    _pairing: TestPairing,
}

const NEW: u64 = 1;
const OLD: u64 = 2;

impl Setup {
    fn new() -> Self {
        let app = TestAppContext::single();
        app.executor().allow_parking();
        let project = TempProject::new();
        let pairing = TestPairing(
            super::SHARED
                .devices
                .peek()
                .get_or_insert_with(Default::default)
                .add("Ada's Phone", 0, devices::Kind::Phone)
                .id,
        );
        let dir = project.0.clone();
        let state = app.update(|cx| {
            let state = cx.new(|cx| AppState::new(None, crate::store::Index::default(), cx));
            cx.set_global(app_state::AppStateHandle(state.clone()));
            state.update(cx, |s, cx| s.add_project_now(dir, cx));
            let (tx, _rx) = mpsc::unbounded();
            let mut remote = Remote::new(tx);
            for (conn, features) in [(NEW, vec![proto::Feature::Roles]), (OLD, Vec::new())] {
                let (outbox, _rx, _) = server::Outbox::detached();
                let granted = rich::Granted::of(&features);
                let device = pairing.0.clone();
                let conn_state = Conn::new(server::Via::Lan, device, Mode::Full, granted, outbox);
                remote.conns.insert(conn, conn_state);
            }
            cx.set_global(remote);
            state
        });
        Setup { app, state, project, _pairing: pairing }
    }

    fn ask(&self, conn: u64, request: Request) -> Result<Response, String> {
        let (done, reply) = std::sync::mpsc::channel();
        self.app
            .spawn(move |mut cx| async move {
                let permit = server::Permit::detached();
                let answer = super::answer(conn, request, &permit, &mut cx).await;
                done.send(answer).expect("the test waits for the answer");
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

    /// A new thread in the project, as the coordinator, with `change`.
    fn new_thread(&self, change: impl FnOnce(&mut proto::NewThread)) -> Request {
        let mut new = proto::NewThread {
            cwd: self.project.0.display().to_string(),
            prompt: "Plan the export.".into(),
            role: Some("coordinator".into()),
            ..Default::default()
        };
        change(&mut new);
        Request::NewThread(new)
    }

    fn thread_count(&self) -> usize {
        self.app.update(|cx| self.state.read(cx).projects.iter().map(|p| p.threads.len()).sum())
    }
}

type Calls = Rc<RefCell<Vec<(String, Vec<String>)>>>;

/// The plugin, answering `resolve` with `answer` and noting each call.
fn fake(answer: Result<&'static str, &'static str>) -> Calls {
    let calls: Calls = Rc::default();
    let seen = calls.clone();
    FAKE_ORCHESTRATOR.set(Some(Box::new(move |method, args| {
        seen.borrow_mut().push((method.to_owned(), args.to_vec()));
        match method {
            "resolve" => answer.map(str::to_owned).map_err(str::to_owned),
            _ => Ok(String::new()),
        }
    })));
    calls
}

const NO_MODELS: &str = r#"{"role":"coordinator","title":"Coordinator","prompt":"Coordinate.",
    "model":null,"effort":null,"account":null,"reason":"The composer's model"}"#;

/// A role with no models: the request's model stays; the role's prompt is
/// the thread's instructions, and the thread is recorded with the role.
#[test]
#[expect(
    clippy::significant_drop_tightening,
    reason = "a false positive: the setup (its pairing) and the spy outlive the request"
)]
fn a_role_with_no_models_keeps_the_drafts_model_and_records_the_thread() {
    let setup = Setup::new();
    let spied = fake(Ok(NO_MODELS));
    let reply = setup.ask(NEW, setup.new_thread(|_| {}));
    FAKE_ORCHESTRATOR.set(None);
    let calls = spied.take();
    let Ok(Response::ThreadStarted { thread }) = reply else { panic!("not started: {reply:?}") };
    let instructions = setup.app.update(|cx| {
        let t = setup.state.read(cx).thread(&thread, cx).expect("the thread");
        t.read(cx).instructions.clone()
    });
    assert_eq!(instructions.as_deref(), Some("Coordinate."));
    // From the roles of the project the thread is filed under.
    let project = crate::plugins::paths::PluginPath::plugin_path(
        dunce::canonicalize(&setup.project.0).unwrap().as_path(),
    );
    assert_eq!(calls[0].1, ["coordinator", "--project", &project]);
    let (method, args) = &calls[1];
    assert_eq!((method.as_str(), args[0].as_str()), ("record", thread.as_str()));
    assert!(args[1].contains(r#""role":"coordinator""#), "{}", args[1]);
}

/// A start with no project resolves from the computer's roles; a named
/// worktree started from a nested project's folder resolves from the
/// project of its main checkout, which it's filed under.
#[test]
#[expect(
    clippy::significant_drop_tightening,
    reason = "a false positive: the setup (its pairing) and the spy outlive the requests"
)]
fn the_role_comes_from_the_project_the_thread_is_filed_under() {
    use crate::plugins::paths::PluginPath as _;
    let setup = Setup::new();
    let spied = fake(Ok(NO_MODELS));
    let projectless = |n: &mut proto::NewThread| {
        n.projectless = true;
        n.cwd.clear();
    };
    // Refused afterwards: this connection didn't ask for that.
    assert!(setup.ask(NEW, setup.new_thread(projectless)).is_err());
    crate::plugins::cli_thread::tests::repo_with_sub(&setup.project.0);
    let repo = dunce::canonicalize(&setup.project.0).unwrap();
    let sub = repo.join("sub");
    setup.app.update(|cx| setup.state.update(cx, |s, cx| s.add_project_now(sub.clone(), cx)));
    let in_worktree = |n: &mut proto::NewThread| {
        n.cwd = sub.display().to_string();
        n.worktree = Some("w1".into());
    };
    let reply = setup.ask(NEW, setup.new_thread(in_worktree));
    FAKE_ORCHESTRATOR.set(None);
    assert!(reply.is_ok(), "{reply:?}");
    let calls = spied.take();
    assert_eq!(calls[0], ("resolve".to_owned(), vec!["coordinator".to_owned()]));
    assert_eq!(calls[1].1, ["coordinator", "--project", &repo.plugin_path()]);
}

/// A role it can't give (none of its models usable here, the plugin off,
/// or a model of it this computer won't start): refused with the reason,
/// and no thread is made.
#[test]
fn a_role_that_cant_be_given_starts_nothing() {
    let setup = Setup::new();
    let before = setup.thread_count();
    fake(Err("No model of role “Coordinator” can be used now:\n- 1st, Opus 5.5: signed out"));
    let err = setup.ask(NEW, setup.new_thread(|_| {})).unwrap_err();
    assert!(err.contains("can be used now") && err.contains("signed out"), "{err}");
    FAKE_ORCHESTRATOR.set(None);
    let err = setup.ask(NEW, setup.new_thread(|_| {})).unwrap_err();
    assert!(err.contains("need the Orchestrator plugin on that computer"), "{err}");
    assert!(err.contains("that computer's Settings → Plugins"), "{err}");
    // The role's model, not the request's, is the one checked.
    fake(Ok(r#"{"role":"coordinator","title":"Coordinator","prompt":"Coordinate.",
        "model":"hal.example:role-model","effort":null,"account":null,"reason":"r"}"#));
    let drafts = |n: &mut proto::NewThread| n.model = Some("hal.example:draft-model".into());
    let err = setup.ask(NEW, setup.new_thread(drafts)).unwrap_err();
    assert!(err.contains("role-model") && !err.contains("draft-model"), "{err}");
    // A role with no models: the request's is checked.
    fake(Ok(NO_MODELS));
    let err = setup.ask(NEW, setup.new_thread(drafts)).unwrap_err();
    FAKE_ORCHESTRATOR.set(None);
    assert!(err.contains("draft-model"), "{err}");
    assert_eq!(setup.thread_count(), before, "no thread was made");
}

/// The role's model, effort and account go together, all or none: one
/// with a model replaces all three of the request's, one without leaves them.
#[test]
fn a_roles_choice_replaces_the_requests_whole() {
    let answer = |json: &str| -> crate::plugins::cli_thread::RoleAnswer {
        serde_json::from_str(json).expect("an answer")
    };
    let request = || proto::NewThread {
        model: Some("hal.claude:draft-model".into()),
        effort: Some("low".into()),
        account: Some("personal".into()),
        ..Default::default()
    };
    let mut new = request();
    super::take_role_choice(
        &answer(
            r#"{"role":"coordinator","title":"Coordinator","prompt":"p",
            "model":"hal.codex:role-model","effort":null,"account":"work","reason":"r"}"#,
        ),
        &mut new,
    );
    let chosen = (new.model.as_deref(), new.effort.as_deref(), new.account.as_deref());
    assert_eq!(chosen, (Some("hal.codex:role-model"), None, Some("work")));
    let mut new = request();
    super::take_role_choice(&answer(NO_MODELS), &mut new);
    let kept = (new.model.as_deref(), new.effort.as_deref(), new.account.as_deref());
    assert_eq!(kept, (Some("hal.claude:draft-model"), Some("low"), Some("personal")));
}

/// A connection that didn't ask for roles (an older computer's, which
/// never sends one) is refused without asking the plugin.
#[test]
fn a_connection_without_roles_is_refused() {
    let setup = Setup::new();
    let before = setup.thread_count();
    let calls = fake(Ok(NO_MODELS));
    let err = setup.ask(OLD, setup.new_thread(|_| {})).unwrap_err();
    FAKE_ORCHESTRATOR.set(None);
    assert_eq!(err, "This connection didn't ask for roles.");
    assert!(calls.borrow().is_empty());
    assert_eq!(setup.thread_count(), before);
}
