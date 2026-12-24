//! The phone's session driven by scripts, as `hal-remote-client`'s own
//! tests drive it (they cover the connection, pairing, reconnects and
//! transcripts): what only the phone does on top, its plugin views
//! (`session_views_tests.rs`) and its item views.

use hal_remote_client::{Credentials, Effect, Secret, ServerPaths};
use hal_remote_proto::secure::{Channel, HostOpening};
use hal_remote_proto::{
    ClientMessage, Event, Item, ItemKind, ReplyResult, Response, ServerMessage, Welcome,
};
use serde_json::{Value, json};

use super::*;
use crate::views::ItemBody;

const HOST: &str = "mac.tail.ts.net:7841";
const TOKEN: &str = "fedcba9876543210fedcba9876543210";
const MAC_ID: &str = "0123456789abcdef";

fn session() -> Session {
    super::session("Pixel".into(), proto::Mode::Full, proto::Hosts::Strict, false)
}

fn device() -> Credentials {
    Credentials::Device { device_id: "d1".into(), token: Secret::new(TOKEN.into()) }
}

fn paths() -> ServerPaths {
    ServerPaths { server_id: MAC_ID.into(), tailnet: Some(HOST.into()), lan: None }
}

fn welcome(token: Option<&str>) -> Response {
    Response::Welcome(Welcome {
        protocol: proto::PROTOCOL,
        host_name: "Studio".into(),
        host_version: "0.1.0".into(),
        device_id: "d1".into(),
        token: token.map(str::to_owned),
        mac_id: MAC_ID.into(),
        tailnet: Some(HOST.into()),
        lan_port: None,
        plugins: Vec::new(),
        features: Vec::new(),
        catalog: None,
        computer_catalog: None,
    })
}

/// The frames sent, as they went on the wire.
fn frames(effects: &[Effect]) -> Vec<Vec<u8>> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Send { frame, .. } => Some(frame.clone()),
            _ => None,
        })
        .collect()
}

fn timer(effects: &[Effect]) -> (u64, u64) {
    effects
        .iter()
        .rev()
        .find_map(|e| match e {
            Effect::SetTimer { timer, delay_ms } => Some((*timer, *delay_ms)),
            _ => None,
        })
        .expect("a timer")
}

fn opened(effects: &[Effect]) -> u64 {
    effects
        .iter()
        .find_map(|e| match e {
            Effect::Open { conn, .. } => Some(*conn),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no open in {effects:?}"))
}

/// The Mac's side of one connection.
struct Mac {
    conn: u64,
    channel: Channel,
}

impl Mac {
    /// Open socket `conn`, answer the app's opening with `secret` as the
    /// host would, and hand the reply back.
    fn accept(s: &mut Session, conn: u64, secret: &str) -> Mac {
        s.on_open(conn);
        let opening = frames(&s.take_effects()).remove(0);
        let (reply, channel) = HostOpening::read(&opening).unwrap().accept(secret).unwrap();
        s.on_binary(conn, &reply);
        Mac { conn, channel }
    }

    /// The requests in `effects`, unsealed: `(id, request without its id)`.
    fn read(&mut self, effects: &[Effect]) -> Vec<(u64, Value)> {
        frames(effects)
            .iter()
            .filter_map(|frame| self.channel.open_json::<ClientMessage>(frame).unwrap())
            .map(|message| {
                let mut json = serde_json::to_value(&message).unwrap();
                json.as_object_mut().unwrap().remove("id");
                (message.id, json)
            })
            .collect()
    }

    fn say(&mut self, s: &mut Session, message: &ServerMessage) {
        for frame in self.channel.seal_json(message).unwrap() {
            s.on_binary(self.conn, &frame);
        }
    }

    fn reply(&mut self, s: &mut Session, id: u64, response: Response) {
        self.say(s, &ServerMessage::Reply { id, result: ReplyResult::Ok(response) });
    }

    fn error(&mut self, s: &mut Session, id: u64, text: &str) {
        self.say(s, &ServerMessage::Reply { id, result: ReplyResult::Error(text.into()) });
    }

    fn event(&mut self, s: &mut Session, event: Event) {
        self.say(s, &ServerMessage::Event(event));
    }
}

/// Handshake on `conn` keyed by `secret` and answer the hello with
/// `welcome`; returns the Mac and the effects after the welcome.
fn handshake(s: &mut Session, conn: u64, secret: &str, welcome: Response) -> (Mac, Vec<Effect>) {
    let mut mac = Mac::accept(s, conn, secret);
    let hello = mac.read(&s.take_effects());
    assert_eq!(hello.len(), 1, "only the hello before the welcome: {hello:?}");
    assert_eq!(hello[0].1["request"], "hello");
    // The archive, chats with no project, the end of the thread list, rich
    // items with their details, PDFs, mentions and roles.
    assert_eq!(
        hello[0].1["features"],
        serde_json::json!([
            "thread_archive",
            "projectless",
            "threads_listed",
            "rich_items",
            "item_detail",
            "documents",
            "mentions",
            "roles"
        ])
    );
    mac.reply(s, hello[0].0, welcome);
    let after = s.take_effects();
    (mac, after)
}

/// Connect as a paired device.
fn connected(s: &mut Session) -> Mac {
    s.set_server(paths(), device());
    let conn = opened(&s.take_effects());
    let (mac, _) = handshake(s, conn, TOKEN, welcome(None));
    s.take_phone_changes();
    mac
}

/// Reconnect after the socket dropped, through the backoff timer.
fn reconnect(s: &mut Session, conn: u64) -> u64 {
    s.on_closed(conn, None);
    let (t, _) = timer(&s.take_effects());
    s.on_timer(t);
    opened(&s.take_effects())
}

fn assistant(id: u64, ix: u64, text: &str, streaming: bool) -> Item {
    Item {
        id,
        ix,
        at: None,
        kind: ItemKind::Assistant { text: text.into(), streaming, images: vec![] },
        meta: None,
    }
}

#[test]
fn pairing_links_keep_their_code_out_of_debug_output() {
    let paths = MacPaths { mac_id: MAC_ID.into(), tailnet: None, lan: None };
    let link = crate::PairingInfo { paths, code: crate::Secret::new("c0de".into()) };
    let credentials = crate::Credentials::PairingCode { code: crate::Secret::new("c0de".into()) };
    let text = format!("{link:?} {credentials:?}");
    assert!(!text.contains("c0de"), "{text}");
}

/// The phone's own markdown views of what the session keeps raw.
#[test]
fn replies_come_as_markdown_blocks() {
    let mut s = session();
    let mut mac = connected(&mut s);
    s.open_thread("t".into());
    let open = mac.read(&s.take_effects());
    let items = vec![assistant(11, 0, "Hello **world**", false)];
    let transcript = proto::Transcript { thread: "t".into(), items, earlier: 0 };
    mac.reply(&mut s, open[0].0, Response::Transcript(transcript));
    let patch = s.take_phone_changes().transcripts.remove(0);
    let ItemBody::Assistant { blocks, streaming: false, .. } = &patch.items[0].body else {
        panic!()
    };
    let crate::MdBlock::Paragraph { spans } = &blocks[0] else { panic!() };
    assert!(spans[1].bold);
}

/// A `hal call` row names the plugin as the Mac's Welcome did.
#[test]
fn hal_calls_name_plugins_as_the_welcome_does() {
    let mut s = session();
    s.set_server(paths(), device());
    let conn = opened(&s.take_effects());
    let Response::Welcome(mut hello) = welcome(None) else { unreachable!() };
    hello.plugins =
        vec![proto::PluginName { id: "halicarnassus.github-pr".into(), name: "GitHub PR".into() }];
    let (mut mac, _) = handshake(&mut s, conn, TOKEN, Response::Welcome(hello));
    s.open_thread("t".into());
    let open = mac.read(&s.take_effects());
    let call = proto::Tool {
        name: "mcp__hal__hal".into(),
        summary: "hal call github-pr show 42".into(),
        input: r#"{"args":["call","github-pr","show","42"]}"#.into(),
        output: None,
        permission: None,
        questions: Vec::new(),
        answers: Vec::new(),
        images: Vec::new(),
        image_captions: Vec::new(),
        documents: Vec::new(),
    };
    let items = vec![Item { id: 1, ix: 0, at: None, kind: ItemKind::Tool(call), meta: None }];
    let transcript = proto::Transcript { thread: "t".into(), items, earlier: 0 };
    mac.reply(&mut s, open[0].0, Response::Transcript(transcript));
    let patch = s.take_phone_changes().transcripts.remove(0);
    let ItemBody::Tool { tool } = &patch.items[0].body else { panic!("{patch:?}") };
    assert_eq!(tool.hal_call.as_ref().unwrap().title, "Halicarnassus · GitHub PR · show");
}

/// Names that change while connected (the Mac's plugins finished loading
/// after a restart) redraw the open threads' `hal call` rows, and only those.
#[test]
fn hal_call_rows_follow_the_macs_plugin_names() {
    let mut s = session();
    let mut mac = connected(&mut s);
    s.open_thread("t".into());
    let open = mac.read(&s.take_effects());
    let call = proto::Tool {
        name: "mcp__hal__hal".into(),
        summary: "hal call github-pr show 42".into(),
        input: r#"{"args":["call","github-pr","show","42"]}"#.into(),
        output: None,
        permission: None,
        questions: Vec::new(),
        answers: Vec::new(),
        images: Vec::new(),
        image_captions: Vec::new(),
        documents: Vec::new(),
    };
    let items = vec![
        Item { id: 1, ix: 0, at: None, kind: ItemKind::Tool(call), meta: None },
        assistant(2, 1, "Done", false),
    ];
    let transcript = proto::Transcript { thread: "t".into(), items, earlier: 0 };
    mac.reply(&mut s, open[0].0, Response::Transcript(transcript));
    let title = |patch: &TranscriptPatch| match &patch.items[0].body {
        ItemBody::Tool { tool } => tool.hal_call.as_ref().unwrap().title.clone(),
        other => panic!("{other:?}"),
    };
    let patch = s.take_phone_changes().transcripts.remove(0);
    assert_eq!(title(&patch), "Halicarnassus · Github-pr · show", "none named yet");

    let plugins =
        vec![proto::PluginName { id: "halicarnassus.github-pr".into(), name: "GitHub PR".into() }];
    mac.event(&mut s, Event::Plugins { plugins: plugins.clone() });
    let patch = s.take_phone_changes().transcripts.remove(0);
    assert!(!patch.reset);
    assert_eq!(patch.items.len(), 1, "only the hal call: {patch:?}");
    assert_eq!(title(&patch), "Halicarnassus · GitHub PR · show");
    // The same names again change nothing.
    mac.event(&mut s, Event::Plugins { plugins });
    assert!(s.take_phone_changes().transcripts.is_empty());
}

/// New plugin names tell the apps to ask again for plugin icons (a plugin
/// with no phone panels changes no catalog when it loads), once.
#[test]
fn new_plugin_names_ask_for_plugin_icons_again() {
    let mut s = session();
    let mut mac = connected(&mut s);
    let _ = s.take_phone_changes();
    let plugins = vec![proto::PluginName { id: "hal.pi".into(), name: "Pi".into() }];
    mac.event(&mut s, Event::Plugins { plugins: plugins.clone() });
    assert!(s.take_phone_changes().plugins_changed);
    assert!(!s.take_phone_changes().plugins_changed, "once");
    mac.event(&mut s, Event::Plugins { plugins });
    assert!(!s.take_phone_changes().plugins_changed, "the same names");
}

fn op_send(op: &str, text: String) -> Request {
    Request::Send {
        mentions: Vec::new(),
        thread: "t".into(),
        text,
        images: Vec::new(),
        queue: false,
        op: Some(op.into()),
    }
}

/// `Changes::held` reports held ops with whether they went out (`None` when
/// unchanged, `Some([])` when cleared): offline queue -> welcome flush -> reply.
#[test]
fn held_ops_track_offline_queue_welcome_flush_and_reply() {
    let mut s = session();
    let mac = connected(&mut s);
    assert_eq!(s.take_phone_changes().held, None);

    // Disconnected: a send waits locally (`sent: false`).
    let conn = reconnect(&mut s, mac.conn);
    s.take_phone_changes();
    let (tx, mut rx) = futures_channel::oneshot::channel();
    s.call(op_send("op-1", "offline".into()), Some(tx)).unwrap();
    assert_eq!(s.take_phone_changes().held, Some(vec![HeldOp { op: "op-1".into(), sent: false }]),);
    // Taking again without change reports `None`, not the same list.
    assert_eq!(s.take_phone_changes().held, None);

    // Welcome flushes held ops in the same transition (`sent: true`).
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    let sent = mac.read(&effects);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1["op"], "op-1");
    assert_eq!(s.take_phone_changes().held, Some(vec![HeldOp { op: "op-1".into(), sent: true }]),);

    // If the connection drops before the reply arrives, it stays `sent: true`
    // (no change in `Changes::held`) and cannot be cancelled.
    let conn = reconnect(&mut s, mac.conn);
    assert_eq!(s.take_phone_changes().held, None);
    assert_eq!(s.cancel_held("op-1"), Err(hal_remote_client::Error::AlreadySent));

    // Reconnect and receive the reply: wakes and clears `held` to `Some([])`.
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    let resent = mac.read(&effects);
    assert_eq!(resent.len(), 1);
    s.take_phone_changes();
    s.take_effects();
    mac.reply(&mut s, resent[0].0, Response::Done);
    assert_eq!(rx.try_recv().unwrap(), Some(Ok(Response::Done)));
    assert!(s.take_effects().contains(&Effect::Wake), "reply to held op wakes caller");
    assert_eq!(s.take_phone_changes().held, Some(Vec::new()));
    assert_eq!(s.take_phone_changes().held, None);
}

/// A seal failure while connected re-holds the op as `sent: false` so the
/// caller still sees it as cancellable.
#[test]
fn held_ops_rehold_unsent_on_seal_failure() {
    let mut s = session();
    let _mac = connected(&mut s);

    // Exceeds `MAX_MESSAGE`, so `Channel::seal_json` returns `Err(TooBig)`.
    let oversized = "x".repeat(hal_remote_proto::secure::MAX_MESSAGE + 1);
    let (tx, mut rx) = futures_channel::oneshot::channel();
    s.call(op_send("op-big", oversized), Some(tx)).unwrap();
    assert_eq!(
        s.take_phone_changes().held,
        Some(vec![HeldOp { op: "op-big".into(), sent: false }]),
    );
    // Because seal failed, it was never sent and `cancel_held` accepts it.
    s.take_effects();
    assert_eq!(s.cancel_held("op-big"), Ok(()));
    assert_eq!(rx.try_recv().unwrap(), Some(Err(hal_remote_client::Error::Cancelled)));
    assert!(s.take_effects().contains(&Effect::Wake), "cancelling held op wakes caller");
    assert_eq!(s.take_phone_changes().held, Some(Vec::new()));
}

/// Cancelling a held op updates `Changes::held` and wakes the caller.
#[test]
fn held_ops_update_and_wake_when_cancelled() {
    let mut s = session();
    let mac = connected(&mut s);
    let _conn = reconnect(&mut s, mac.conn);
    s.take_phone_changes();

    let (tx_a, mut rx_a) = futures_channel::oneshot::channel();
    let (tx_b, mut rx_b) = futures_channel::oneshot::channel();
    s.call(op_send("a", "first".into()), Some(tx_a)).unwrap();
    s.call(op_send("b", "second".into()), Some(tx_b)).unwrap();
    assert_eq!(
        s.take_phone_changes().held,
        Some(vec![HeldOp { op: "a".into(), sent: false }, HeldOp { op: "b".into(), sent: false },]),
    );

    s.take_effects();
    assert_eq!(s.cancel_held("a"), Ok(()));
    assert_eq!(rx_a.try_recv().unwrap(), Some(Err(hal_remote_client::Error::Cancelled)));
    assert!(s.take_effects().contains(&Effect::Wake));
    assert_eq!(s.take_phone_changes().held, Some(vec![HeldOp { op: "b".into(), sent: false }]),);

    s.take_effects();
    assert_eq!(s.cancel_held("b"), Ok(()));
    assert_eq!(rx_b.try_recv().unwrap(), Some(Err(hal_remote_client::Error::Cancelled)));
    assert!(s.take_effects().contains(&Effect::Wake));
    assert_eq!(s.take_phone_changes().held, Some(Vec::new()));
}

/// The welcome of a Mac that knows roles.
fn roles() -> Response {
    let Response::Welcome(mut welcome) = welcome(None) else { unreachable!() };
    welcome.features = vec![proto::Feature::Roles];
    Response::Welcome(welcome)
}

/// A new thread in `/repo` with Orchestrate on.
fn start(op: &str) -> Request {
    Request::NewThread(proto::NewThread::from(crate::NewThreadOptions {
        cwd: "/repo".into(),
        prompt: "Plan the export".into(),
        images: vec![],
        worktree: None,
        new_worktree: true,
        model: Some("opus".into()),
        effort: None,
        mode: None,
        op: op.into(),
        projectless: false,
        account: None,
        orchestrate: true,
    }))
}

/// The Mac's project list: `/repo`, saying `orchestrate`.
fn repo(orchestrate: Option<bool>) -> Event {
    let project = proto::Project {
        path: "/repo".into(),
        name: "repo".into(),
        icon: None,
        threads: vec![],
        git: Some(true),
        projectless: false,
        orchestrate,
    };
    Event::Projects { projects: vec![project] }
}

/// A Mac whose Orchestrator is off gives no role though it granted roles
/// when the phone connected: the phone asks it for none, says why, and
/// doesn't start the thread without. Neither does one made offline, as the
/// first thing to go after the reconnect.
#[test]
fn no_role_is_asked_of_a_mac_whose_orchestrator_is_off() {
    let mut s = session();
    s.set_server(paths(), device());
    let conn = opened(&s.take_effects());
    let (mut mac, _) = handshake(&mut s, conn, TOKEN, roles());
    let why = |rx: &mut futures_channel::oneshot::Receiver<_>| {
        let answer: Result<Response, hal_remote_client::Error> = rx.try_recv().unwrap().unwrap();
        crate::ClientError::from(answer.unwrap_err()).to_string()
    };
    mac.event(&mut s, repo(Some(true)));
    mac.event(&mut s, repo(None));
    s.take_effects();
    let (tx, mut rx) = futures_channel::oneshot::channel();
    s.call(start("op-1"), Some(tx)).unwrap();
    assert!(mac.read(&s.take_effects()).is_empty(), "nothing goes out");
    assert_eq!(why(&mut rx), proto::ROLES_OFF);

    // Turned on again: it goes, and the link drops before the answer.
    mac.event(&mut s, repo(Some(false)));
    s.take_effects();
    let (tx, mut sent) = futures_channel::oneshot::channel();
    s.call(start("op-2"), Some(tx)).unwrap();
    assert_eq!(mac.read(&s.take_effects())[0].1["role"], "coordinator");
    let conn = reconnect(&mut s, mac.conn);
    let (tx, mut held) = futures_channel::oneshot::channel();
    s.call(start("op-3"), Some(tx)).unwrap();
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, roles());
    assert!(mac.read(&effects).is_empty(), "not before the list says it can");
    assert_eq!(held.try_recv(), Ok(None), "it waits");
    mac.event(&mut s, repo(None));
    assert!(mac.read(&s.take_effects()).is_empty(), "nothing goes out");
    assert_eq!(why(&mut held), proto::ROLES_OFF);
    // The Mac may have run this one before the link dropped.
    assert_eq!(sent.try_recv().unwrap(), Some(Err(hal_remote_client::Error::Unconfirmed)));
}

/// A start with Orchestrate on, made offline, keeps its role until the
/// connection is back, and goes with it again under the same op when the
/// answer never came: the Mac does an op once, so it starts once. A Mac
/// that no longer gives roles isn't asked to start it without.
#[test]
fn a_held_start_keeps_its_role_through_reconnects() {
    let mut s = session();
    let mac = connected(&mut s);
    let conn = reconnect(&mut s, mac.conn);
    let (tx, mut rx) = futures_channel::oneshot::channel();
    s.call(start("op-1"), Some(tx)).unwrap();
    let (mut mac, _) = handshake(&mut s, conn, TOKEN, roles());
    mac.event(&mut s, repo(Some(false)));
    let sent = mac.read(&s.take_effects());
    assert_eq!(sent.len(), 1);
    assert_eq!((&sent[0].1["role"], &sent[0].1["op"]), (&"coordinator".into(), &"op-1".into()));
    // The link drops before the answer.
    let conn = reconnect(&mut s, mac.conn);
    let (mut mac, _) = handshake(&mut s, conn, TOKEN, roles());
    mac.event(&mut s, repo(Some(false)));
    let again = mac.read(&s.take_effects());
    assert_eq!(again.len(), 1);
    assert_eq!((&again[0].1["role"], &again[0].1["op"]), (&"coordinator".into(), &"op-1".into()));
    mac.reply(&mut s, again[0].0, Response::ThreadStarted { thread: "t-9".into() });
    assert!(matches!(rx.try_recv().unwrap(), Some(Ok(Response::ThreadStarted { .. }))));

    let conn = reconnect(&mut s, mac.conn);
    let (tx, mut rx) = futures_channel::oneshot::channel();
    s.call(start("op-2"), Some(tx)).unwrap();
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    assert!(mac.read(&effects).is_empty(), "never without its role");
    let refused = rx.try_recv().unwrap().unwrap().unwrap_err().to_string();
    assert!(refused.contains("Update the app on that computer"), "{refused}");
}

#[test]
fn notifications_mode_requests_only_notification_features() {
    let without_secrets =
        options("Pixel".into(), proto::Mode::Notifications, proto::Hosts::Strict, false);
    assert_eq!(without_secrets.features, vec![proto::Feature::Projectless]);

    let with_secrets =
        options("Pixel".into(), proto::Mode::Notifications, proto::Hosts::Strict, true);
    assert_eq!(
        with_secrets.features,
        vec![proto::Feature::Projectless, proto::Feature::SecretRequests]
    );
}

#[path = "session_views_tests.rs"]
mod plugin_views;
