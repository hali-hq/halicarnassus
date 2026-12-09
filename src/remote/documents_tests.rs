//! PDFs a tool call showed, served whole to a client that asked
//! ([`Feature::Documents`], #579): only refs this computer handed out, only
//! PDFs, within the size limit, and nothing for a client that didn't ask.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use futures::channel::mpsc;
use gpui::{AppContext as _, TestAppContext};
use hal_remote_proto::{self as proto, Feature, Mode, Request, Response};

use super::test_resources::TestPairing;
use super::{Conn, Remote, devices, rich, server};
use crate::app_state::{self, AppState};

/// Connection 1 asked for documents, 2 (an older computer) didn't.
struct Setup {
    app: TestAppContext,
    dir: PathBuf,
    _pairing: TestPairing,
}

impl Setup {
    fn new(name: &str) -> Self {
        let app = TestAppContext::single();
        app.executor().allow_parking();
        let device = TestPairing(
            super::SHARED
                .devices
                .peek()
                .get_or_insert_with(Default::default)
                .add("Ada's MacBook Pro", 0, devices::Kind::Computer)
                .id,
        );
        let dir = std::env::temp_dir().join(format!("hal-docs-{}-{name}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        app.update(|cx| {
            let state = cx.new(|cx| AppState::new(None, crate::store::Index::default(), cx));
            cx.set_global(app_state::AppStateHandle(state));
            let (tx, _rx) = mpsc::unbounded();
            let mut remote = Remote::new(tx);
            for (conn, features) in [(1, vec![Feature::Documents]), (2, vec![])] {
                let (outbox, _rx, _) = server::Outbox::detached();
                remote.conns.insert(
                    conn,
                    Conn {
                        via: server::Via::Lan,
                        device: device.0.clone(),
                        mode: Mode::Full,
                        granted: rich::Granted::of(&features),
                        out: outbox,
                        open: HashMap::new(),
                    },
                );
            }
            cx.set_global(remote);
        });
        Setup { app, dir, _pairing: device }
    }

    /// The ref handing out `path` as a document (or as a picture) gets.
    fn hand_out(&self, path: &Path, document: bool) -> proto::ImageRef {
        self.app.update(|cx| {
            let images = &mut cx.global_mut::<Remote>().images;
            if document { images.document(path) } else { images.file(path) }.unwrap()
        })
    }

    fn ask(&self, conn: u64, document: &proto::ImageRef) -> Result<Response, String> {
        let request = Request::Document { document: document.clone() };
        let (done, reply) = std::sync::mpsc::channel();
        self.app
            .spawn(move |mut cx| async move {
                let permit = server::Permit::detached();
                let reply = super::answer(conn, request, &permit, &mut cx).await;
                done.send(reply).expect("the test waits for it");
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
}

impl Drop for Setup {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

#[test]
fn a_pdf_handed_out_is_served_whole_to_a_client_that_asked() {
    let s = Setup::new("served");
    let pdf = s.dir.join("report.pdf");
    std::fs::write(&pdf, b"%PDF-1.4 report").unwrap();
    let document = s.hand_out(&pdf, true);
    let Ok(Response::Document { data_base64 }) = s.ask(1, &document) else { panic!("served") };
    let bytes = base64::engine::general_purpose::STANDARD.decode(data_base64).unwrap();
    assert_eq!(bytes, b"%PDF-1.4 report");
    // An older computer that didn't ask for documents.
    let refused = s.ask(2, &document).unwrap_err();
    assert!(refused.contains("Update the app"), "{refused}");
}

#[test]
fn only_pdf_refs_this_computer_sent_are_served() {
    let s = Setup::new("refs");
    let pdf = s.dir.join("never-sent.pdf");
    std::fs::write(&pdf, b"%PDF").unwrap();
    // A ref never handed out, made up the same way.
    let (made_up, _) = super::convert::Images::stage_document(&pdf).unwrap();
    assert_eq!(s.ask(1, &made_up), Err("No such document.".into()));
    // A picture's ref: served as a picture only.
    let png = s.dir.join("shot.png");
    std::fs::write(&png, b"png").unwrap();
    let picture = s.hand_out(&png, false);
    assert_eq!(s.ask(1, &picture), Err("No such document.".into()));
    // Handed out, then gone from the disk.
    let gone = s.dir.join("gone.pdf");
    std::fs::write(&gone, b"%PDF").unwrap();
    let document = s.hand_out(&gone, true);
    std::fs::remove_file(&gone).unwrap();
    assert!(s.ask(1, &document).unwrap_err().contains("Couldn't read it"));
}

#[test]
fn a_pdf_past_the_limit_is_refused() {
    let s = Setup::new("big");
    let pdf = s.dir.join("huge.pdf");
    let file = std::fs::File::create(&pdf).unwrap();
    file.set_len(proto::MAX_DOCUMENT_BYTES + 1).unwrap();
    let document = s.hand_out(&pdf, true);
    let refused = s.ask(1, &document).unwrap_err();
    assert!(refused.contains("too big"), "{refused}");
}
