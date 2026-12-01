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
    super::session("Pixel".into(), proto::Mode::Full, proto::Hosts::Strict)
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
    assert!(hello[0].1.get("features").is_none(), "the phone asks for nothing new");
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

#[path = "session_views_tests.rs"]
mod plugin_views;
