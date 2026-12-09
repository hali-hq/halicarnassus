//! The composer's lists for a paired computer ([`proto::Feature::Completion`]):
//! files of a listed folder, commands of a thread, and the refusals.

use std::collections::HashMap;

use futures::channel::mpsc;
use gpui::{AppContext as _, TestAppContext};
use hal_remote_proto::{self as proto, Mode, Request, Response};

use super::test_resources::{TempProject, TestPairing};
use super::{Conn, Remote, devices, rich, server};
use crate::app_state::{self, AppState};

/// A computer that asked for the lists, and an older one that didn't.
const NEW: u64 = 1;
const OLD: u64 = 2;

struct Setup {
    app: TestAppContext,
    project: TempProject,
    _pairing: TestPairing,
}

impl Setup {
    fn new() -> Self {
        let app = TestAppContext::single();
        app.executor().allow_parking();
        let project = TempProject::new();
        std::fs::create_dir(project.0.join("src")).unwrap();
        let pairing = TestPairing(
            super::SHARED
                .devices
                .peek()
                .get_or_insert_with(Default::default)
                .add("Ada's MacBook Pro", 0, devices::Kind::Computer)
                .id,
        );
        let dir = project.0.clone();
        app.update(|cx| {
            let state = cx.new(|cx| AppState::new(None, crate::store::Index::default(), cx));
            cx.set_global(app_state::AppStateHandle(state.clone()));
            crate::project::index_for_test(&dir, &["README.md", "src/main.rs"], cx);
            state.update(cx, |s, cx| s.add_project_now(dir, cx));
            let (tx, _rx) = mpsc::unbounded();
            let mut remote = Remote::new(tx);
            for (conn, features) in [(NEW, vec![proto::Feature::Completion]), (OLD, vec![])] {
                let (outbox, _rx, _) = server::Outbox::detached();
                let conn_state = Conn {
                    via: server::Via::Lan,
                    device: pairing.0.clone(),
                    mode: Mode::Full,
                    granted: rich::Granted::of(&features),
                    out: outbox,
                    open: HashMap::new(),
                };
                remote.conns.insert(conn, conn_state);
            }
            cx.set_global(remote);
        });
        Setup { app, project, _pairing: pairing }
    }

    fn ask(&self, conn: u64, request: Request) -> Result<Response, String> {
        let (done, reply) = std::sync::mpsc::channel();
        self.app
            .spawn(move |mut cx| async move {
                let permit = server::Permit::detached();
                let _ = done.send(super::answer(conn, request, &permit, &mut cx).await);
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

    fn search(&self, conn: u64, cwd: &str, query: &str) -> Result<Response, String> {
        let request = Request::SearchFiles { cwd: cwd.into(), query: query.into(), limit: 1000 };
        self.ask(conn, request)
    }
}

#[test]
fn finds_a_listed_projects_files() {
    let setup = Setup::new();
    let cwd = setup.project.0.display().to_string();
    let found = setup.search(NEW, &cwd, "main").unwrap();
    assert_eq!(found, Response::Files { paths: vec!["src/main.rs".into()] });
}

#[test]
fn refuses_a_connection_that_didnt_ask_and_an_unlisted_folder() {
    let setup = Setup::new();
    let cwd = setup.project.0.display().to_string();
    assert!(setup.search(OLD, &cwd, "main").is_err());
    let commands = Request::Commands { thread: None, cwd: Some(cwd), model: None, skills: false };
    assert!(setup.ask(OLD, commands).is_err());
    let outside = setup.project.0.join("src").display().to_string();
    let err = setup.search(NEW, &outside, "main").unwrap_err();
    assert!(err.contains("isn't a folder this computer lists"), "{err}");
    let err = setup.search(NEW, "/", "etc").unwrap_err();
    assert!(err.contains("isn't a folder"), "{err}");
}

#[test]
fn commands_of_a_missing_thread_are_refused_and_a_folder_with_no_provider_has_none() {
    let setup = Setup::new();
    let gone =
        Request::Commands { thread: Some("nope".into()), cwd: None, model: None, skills: false };
    assert!(setup.ask(NEW, gone).unwrap_err().contains("no such thread"));
    let cwd = setup.project.0.display().to_string();
    let request = Request::Commands {
        thread: None,
        cwd: Some(cwd),
        model: Some("hal.nobody:model".into()),
        skills: true,
    };
    assert_eq!(setup.ask(NEW, request).unwrap(), Response::Commands { commands: Vec::new() });
}
