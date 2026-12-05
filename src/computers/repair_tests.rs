//! #420: what was on its way under an earlier pairing stops before anything
//! can go on the new link.

use super::{
    Global_, Remotes, ServerState, actions,
    mirror::{Mirror, ServerInfo},
    model::Computers,
    sends::{Image, State},
};
use futures::channel::mpsc;

const S: &str = "0123456789abcdef";

/// A connected computer with a new thread's message waiting to upload its
/// image; `paired_again`: its pairing has just completed, not handled yet.
/// The send's op.
fn app(paired_again: bool) -> (gpui::TestAppContext, String) {
    let app = gpui::TestAppContext::single();
    let op = app.update(|cx| {
        let mut mirror = Mirror::default();
        mirror.set_servers(vec![ServerInfo {
            id: S.into(),
            name: "B".into(),
            initials: None,
            state: ServerState::Connected,
            device_id: None,
        }]);
        let mut remotes = Remotes { mirror, ..Remotes::default() };
        let sends = &mut remotes.acting.sends;
        let draft = sends.new_draft(S, "/p");
        let draft_id = draft.rsplit(':').next().unwrap().to_owned();
        let op = sends.add(S, &draft_id, "start".into(), 1, false, 0).unwrap();
        let image = Image {
            name: "a.png".into(),
            media_type: "image/png".into(),
            bytes: vec![7; 4].into(),
        };
        sends.read(&op, Ok(vec![image]));
        cx.set_global(remotes);
        let mut model = Computers::default();
        if paired_again {
            model.paired_again_for_test(S);
        }
        let (tx, _) = mpsc::unbounded();
        cx.set_global(Global_ {
            model,
            tx,
            worker: None,
            network: None,
            browser: None,
            watch_failed: false,
        });
        op
    });
    (app, op)
}

fn state(app: &gpui::TestAppContext, op: &str) -> State {
    app.update(|cx| cx.global::<Remotes>().acting.sends.get(op).unwrap().state)
}

/// A pump that comes before the pairing's own handling still stops the
/// old pairing's send first: it never starts uploading on the new link.
#[test]
fn nothing_pumps_on_the_new_link_before_pairing_again_is_handled() {
    let (app, op) = app(true);
    app.update(actions::pump);
    assert_eq!(state(&app, &op), State::Failed);
    app.update(actions::pump);
    assert_eq!(state(&app, &op), State::Failed);
}

/// Without a new pairing, the same pump uploads it.
#[test]
fn without_a_new_pairing_it_goes() {
    let (app, op) = app(false);
    app.update(actions::pump);
    assert_eq!(state(&app, &op), State::Uploading);
}
