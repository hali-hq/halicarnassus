//! The session against a scripted host: features, seen, details and raw
//! patches. (The connection itself, pairing and reconnects are tested
//! through the phone core, `mobile/core/src/session_tests.rs`, which drives
//! this session.)

use hal_remote_proto::secure::{Channel, HostOpening};
use hal_remote_proto::{
    self as proto, ClientMessage, DetailChunk, DetailPart, Event, Feature, Item, ItemKind,
    ItemMeta, ReplyResult, Request, Response, ServerMessage, Welcome,
};
use serde_json::{Value, json};

use crate::*;

const HOST: &str = "mac.tail.ts.net:7841";
const TOKEN: &str = "fedcba9876543210fedcba9876543210";
const SERVER_ID: &str = "0123456789abcdef";

fn session(features: &[Feature]) -> Session {
    let options = Options {
        device_name: "Desk".into(),
        mode: proto::Mode::Full,
        hosts: proto::Hosts::Strict,
        features: features.to_vec(),
    };
    Session::new(options, ())
}

fn paths() -> ServerPaths {
    ServerPaths { server_id: SERVER_ID.into(), tailnet: Some(HOST.into()), lan: None }
}

fn device() -> Credentials {
    Credentials::Device { device_id: "d1".into(), token: Secret::new(TOKEN.into()) }
}

/// A host's welcome, granting `features`.
fn welcome(features: &[Feature]) -> Response {
    Response::Welcome(Welcome {
        protocol: proto::PROTOCOL,
        host_name: "Studio".into(),
        host_version: "0.1.0".into(),
        device_id: "d1".into(),
        mac_id: SERVER_ID.into(),
        tailnet: Some(HOST.into()),
        lan_port: None,
        plugins: Vec::new(),
        features: features.to_vec(),
        catalog: None,
        computer_catalog: None,
        token: None,
    })
}

fn frames(effects: &[Effect]) -> Vec<Vec<u8>> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Send { frame, .. } => Some(frame.clone()),
            _ => None,
        })
        .collect()
}

/// The host's side of one connection.
struct Host {
    conn: u64,
    channel: Channel,
}

impl Host {
    /// Connect `s` (set up with [`device`]) and welcome it, granting
    /// `features`. The hello it said, without its id.
    fn connect(s: &mut Session, features: &[Feature]) -> (Host, Value) {
        let effects = s.take_effects();
        let conn = effects
            .iter()
            .find_map(|e| match e {
                Effect::Open { conn, .. } => Some(*conn),
                _ => None,
            })
            .expect("an open");
        s.on_open(conn);
        let opening = frames(&s.take_effects()).remove(0);
        let (reply, channel) = HostOpening::read(&opening).unwrap().accept(TOKEN).unwrap();
        s.on_binary(conn, &reply);
        let mut host = Host { conn, channel };
        let hello = host.read(s).remove(0);
        host.reply(s, hello.0, welcome(features));
        (host, hello.1)
    }

    /// The requests `s` sent since last asked: `(id, request without id)`.
    fn read(&mut self, s: &mut Session) -> Vec<(u64, Value)> {
        frames(&s.take_effects())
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

    fn event(&mut self, s: &mut Session, event: Event) {
        self.say(s, &ServerMessage::Event(event));
    }
}

/// The kinds of the requests, in order.
fn kinds(requests: &[(u64, Value)]) -> Vec<String> {
    requests.iter().map(|(_, r)| r["request"].as_str().unwrap().to_owned()).collect()
}

/// Drop the connection and come back through the backoff timer.
fn reconnect(s: &mut Session, host: &Host, features: &[Feature]) -> (Host, Value) {
    s.on_closed(host.conn, None);
    let timer = s
        .take_effects()
        .iter()
        .find_map(|e| match e {
            Effect::SetTimer { timer, .. } => Some(*timer),
            _ => None,
        })
        .unwrap();
    s.on_timer(timer);
    Host::connect(s, features)
}

fn item(id: u64, ix: u64, rev: Option<u64>) -> Item {
    Item {
        id,
        ix,
        at: None,
        kind: ItemKind::Notice {
            text: format!("item {id}"),
            error: false,
            divider: false,
            folder_gone: None,
        },
        meta: rev.map(|rev| Box::new(ItemMeta { rev, ..ItemMeta::default() })),
    }
}

fn transcript(items: Vec<Item>) -> Response {
    Response::Transcript(proto::Transcript { thread: "t".into(), items, earlier: 0 })
}

#[test]
fn a_client_that_asks_for_nothing_says_hello_as_the_phone_always_did() {
    let mut s = session(&[]);
    s.set_server(paths(), device());
    let (mut host, hello) = Host::connect(&mut s, &Feature::ALL);
    assert_eq!(hello, json!({"request": "hello", "protocol": proto::PROTOCOL, "mode": "full"}));
    // A host that grants what wasn't asked grants nothing.
    assert!(!s.granted(Feature::SeenApart) && !s.granted(Feature::RichItems));
    // Opening marks seen on the host, and after a reconnect it opens again.
    s.open_thread("t".into());
    assert_eq!(kinds(&host.read(&mut s)), ["open_thread"]);
    let (mut host, _) = reconnect(&mut s, &host, &[]);
    assert_eq!(kinds(&host.read(&mut s)), ["open_thread"]);
}

#[test]
fn on_a_host_with_seen_apart_opening_only_follows_and_mark_seen_marks() {
    let asked = [Feature::SeenApart];
    let mut s = session(&asked);
    s.set_server(paths(), device());
    let (mut host, hello) = Host::connect(&mut s, &Feature::ALL);
    assert_eq!(hello["features"], json!(["seen_apart"]));
    assert!(s.granted(Feature::SeenApart));
    assert!(!s.granted(Feature::RichItems), "not asked for");
    s.open_thread("t".into());
    assert_eq!(kinds(&host.read(&mut s)), ["open_thread"]);
    s.mark_seen("t");
    let sent = host.read(&mut s);
    assert_eq!(sent[0].1, json!({"request": "mark_seen", "thread": "t"}));
    // A reconnect follows it again, without marking it seen.
    let (mut host, _) = reconnect(&mut s, &host, &Feature::ALL);
    assert_eq!(kinds(&host.read(&mut s)), ["open_thread"]);
}

#[test]
fn on_an_older_host_a_thread_opens_only_when_the_user_looks() {
    let asked = [Feature::SeenApart, Feature::RichItems];
    let mut s = session(&asked);
    s.set_server(paths(), device());
    // An older host: its welcome grants nothing.
    let (mut host, _) = Host::connect(&mut s, &[]);
    s.take_changes();
    s.open_thread("t".into());
    assert!(host.read(&mut s).is_empty(), "opening would mark it seen: not yet");
    let patch = s.take_changes().transcripts.remove(0);
    assert!(patch.waiting_for_visit && !patch.loaded);
    // The user looks: now it opens (which marks it seen there).
    s.mark_seen("t");
    let open = host.read(&mut s);
    assert_eq!(kinds(&open), ["open_thread"]);
    host.reply(&mut s, open[0].0, transcript(vec![item(1, 0, None)]));
    let patch = s.take_changes().transcripts.remove(0);
    assert!(!patch.waiting_for_visit && patch.loaded && patch.items.len() == 1);
    // A reconnect in the background doesn't open it again: what was held
    // stays, marked as waiting for the user.
    let (mut host, _) = reconnect(&mut s, &host, &[]);
    assert!(host.read(&mut s).is_empty());
    let patch = s.take_changes().transcripts.remove(0);
    assert!(patch.waiting_for_visit && !patch.reset);
    s.mark_seen("t");
    assert_eq!(kinds(&host.read(&mut s)), ["open_thread"]);
    // A thread that isn't open isn't opened just to mark it.
    s.mark_seen("other");
    assert!(host.read(&mut s).is_empty());
}

#[test]
fn on_an_older_host_a_gap_waits_for_the_user_rather_than_reopening() {
    let mut s = session(&[Feature::SeenApart]);
    s.set_server(paths(), device());
    let (mut host, _) = Host::connect(&mut s, &[]);
    s.open_thread("t".into());
    s.mark_seen("t");
    let open = host.read(&mut s);
    host.reply(&mut s, open[0].0, transcript(vec![item(1, 0, None)]));
    s.take_changes();
    // A delta that doesn't fit what's held: reopening would mark it seen.
    host.event(&mut s, Event::Items { thread: "t".into(), items: vec![item(3, 2, None)], len: 3 });
    assert!(host.read(&mut s).is_empty(), "not reopened behind the user's back");
    assert!(s.take_changes().transcripts.remove(0).waiting_for_visit);
    s.mark_seen("t");
    assert_eq!(kinds(&host.read(&mut s)), ["open_thread"]);
}

#[test]
fn patches_carry_items_raw_with_their_ids_and_meta() {
    let mut s = session(&[Feature::RichItems]);
    s.set_server(paths(), device());
    let (mut host, _) = Host::connect(&mut s, &Feature::ALL);
    s.open_thread("t".into());
    let open = host.read(&mut s);
    // Ids are the host's u64s, whatever their size.
    let big = u64::MAX - 1;
    host.reply(&mut s, open[0].0, transcript(vec![item(big, 0, Some(5))]));
    let patch = s.take_changes().transcripts.remove(0);
    assert_eq!(patch.items[0].id, big);
    assert_eq!(patch.items[0].meta.as_ref().unwrap().rev, 5);
    host.event(
        &mut s,
        Event::Items { thread: "t".into(), items: vec![item(big, 0, Some(6))], len: 1 },
    );
    let patch = s.take_changes().transcripts.remove(0);
    assert!(!patch.reset);
    assert_eq!(patch.items[0].meta.as_ref().unwrap().rev, 6);
}

#[test]
fn details_load_in_chunks_for_one_revision() {
    let features = [Feature::RichItems, Feature::ItemDetail];
    let mut s = session(&features);
    s.set_server(paths(), device());
    let (mut host, _) = Host::connect(&mut s, &features);
    s.open_thread("t".into());
    let open = host.read(&mut s);
    host.reply(&mut s, open[0].0, transcript(vec![item(1, 0, Some(5))]));
    s.take_changes();

    s.request_detail("t", 1, DetailPart::ToolOutput);
    let asked = host.read(&mut s);
    assert_eq!(
        asked[0].1,
        json!({"request": "item_detail", "thread": "t", "item": 1, "rev": 5,
               "part": "tool_output", "offset": 0})
    );
    assert_eq!(s.take_changes().details[0].state, DetailState::Loading);
    let chunk = |offset: u64, text: &str| {
        Response::ItemDetail(DetailChunk {
            item: 1,
            rev: 5,
            part: DetailPart::ToolOutput,
            offset,
            text: text.into(),
            total: 6,
            truncated: false,
        })
    };
    host.reply(&mut s, asked[0].0, chunk(0, "abc"));
    let next = host.read(&mut s);
    assert_eq!(next[0].1["offset"], 3);
    host.reply(&mut s, next[0].0, chunk(3, "def"));
    let update = s.take_changes().details.remove(0);
    assert_eq!(update.state, DetailState::Ready { text: "abcdef".into(), truncated: false });

    // The item changes: the detail is out of date.
    host.event(
        &mut s,
        Event::Items { thread: "t".into(), items: vec![item(1, 0, Some(9))], len: 1 },
    );
    assert_eq!(s.take_changes().details[0].state, DetailState::Outdated);

    // Loading when the connection drops: it fails, and can be asked again.
    s.request_detail("t", 1, DetailPart::ToolOutput);
    host.read(&mut s);
    s.on_closed(host.conn, None);
    let changes = s.take_changes();
    assert!(changes.details.iter().any(|u| matches!(u.state, DetailState::Failed(_))));
}

/// Open thread "t" holding `items`, on a connection granting the detail
/// features. The host, ready for detail requests.
fn open_for_details(s: &mut Session, items: Vec<Item>) -> Host {
    let features = [Feature::RichItems, Feature::ItemDetail];
    s.set_server(paths(), device());
    let (mut host, _) = Host::connect(s, &features);
    s.open_thread("t".into());
    let open = host.read(s);
    host.reply(s, open[0].0, transcript(items));
    s.take_changes();
    host
}

/// A chunk of item `item`'s output at `rev`.
fn output_chunk(item: u64, rev: u64, offset: u64, text: &str, total: u64) -> Response {
    Response::ItemDetail(DetailChunk {
        item,
        rev,
        part: DetailPart::ToolOutput,
        offset,
        text: text.into(),
        total,
        truncated: false,
    })
}

#[test]
fn a_detail_mid_load_is_dropped_when_its_item_changes() {
    let mut s = session(&[Feature::RichItems, Feature::ItemDetail]);
    let mut host = open_for_details(&mut s, vec![item(1, 0, Some(5))]);
    s.request_detail("t", 1, DetailPart::ToolOutput);
    let asked = host.read(&mut s);
    host.reply(&mut s, asked[0].0, output_chunk(1, 5, 0, "abc", 6));
    let next = host.read(&mut s);
    s.take_changes();
    // The item changes before the last chunk comes.
    host.event(
        &mut s,
        Event::Items { thread: "t".into(), items: vec![item(1, 0, Some(6))], len: 1 },
    );
    assert_eq!(s.take_changes().details[0].state, DetailState::Outdated);
    // The old load's last chunk is dropped: nothing to show, nothing asked.
    host.reply(&mut s, next[0].0, output_chunk(1, 5, 3, "def", 6));
    assert!(s.take_changes().details.is_empty());
    assert!(host.read(&mut s).is_empty());
    // Asked again, it loads the new revision.
    s.request_detail("t", 1, DetailPart::ToolOutput);
    let asked = host.read(&mut s);
    assert_eq!((asked[0].1["rev"].as_u64(), asked[0].1["offset"].as_u64()), (Some(6), Some(0)));
}

#[test]
fn a_reconnect_outdates_details_even_at_a_reused_revision() {
    let features = [Feature::RichItems, Feature::ItemDetail];
    let mut s = session(&features);
    let mut host = open_for_details(&mut s, vec![item(1, 0, Some(5))]);
    s.request_detail("t", 1, DetailPart::ToolOutput);
    let asked = host.read(&mut s);
    host.reply(&mut s, asked[0].0, output_chunk(1, 5, 0, "old", 3));
    assert!(matches!(s.take_changes().details[0].state, DetailState::Ready { .. }));
    // The host restarted: its revisions start again, and 5 comes back.
    let (mut host, _) = reconnect(&mut s, &host, &features);
    let changes = s.take_changes();
    assert!(changes.details.iter().any(|u| u.state == DetailState::Outdated));
    let open = host.read(&mut s);
    assert_eq!(kinds(&open), ["open_thread"]);
    host.reply(&mut s, open[0].0, transcript(vec![item(1, 0, Some(5))]));
    s.take_changes();
    // Same revision, new connection: fetched afresh, not the old text.
    s.request_detail("t", 1, DetailPart::ToolOutput);
    let asked = host.read(&mut s);
    assert_eq!(kinds(&asked), ["item_detail"]);
    host.reply(&mut s, asked[0].0, output_chunk(1, 5, 0, "new", 3));
    let ready = DetailState::Ready { text: "new".into(), truncated: false };
    assert_eq!(s.take_changes().details[0].state, ready);
}

#[test]
fn a_failed_detail_is_asked_for_again() {
    let mut s = session(&[Feature::RichItems, Feature::ItemDetail]);
    let mut host = open_for_details(&mut s, vec![item(1, 0, Some(5))]);
    s.request_detail("t", 1, DetailPart::ToolOutput);
    let asked = host.read(&mut s);
    let failed =
        ServerMessage::Reply { id: asked[0].0, result: ReplyResult::Error("Gone".into()) };
    host.say(&mut s, &failed);
    let update = s.take_changes().details.remove(0);
    assert_eq!(update.state, DetailState::Failed("Gone".into()));
    s.request_detail("t", 1, DetailPart::ToolOutput);
    let asked = host.read(&mut s);
    assert_eq!(kinds(&asked), ["item_detail"], "a retry asks the host again");
    host.reply(&mut s, asked[0].0, output_chunk(1, 5, 0, "abc", 3));
    assert!(matches!(s.take_changes().details[0].state, DetailState::Ready { .. }));
}

#[test]
fn a_detail_asked_for_while_disconnected_fails_at_once() {
    let mut s = session(&[Feature::RichItems, Feature::ItemDetail]);
    let host = open_for_details(&mut s, vec![item(1, 0, Some(5))]);
    s.on_closed(host.conn, None);
    s.take_changes();
    s.request_detail("t", 1, DetailPart::ToolOutput);
    let update = s.take_changes().details.remove(0);
    assert_eq!(update.state, DetailState::Failed("Not connected to the computer".into()));
}

#[test]
fn opening_a_thread_again_outdates_its_details() {
    let mut s = session(&[Feature::RichItems, Feature::ItemDetail]);
    let mut host = open_for_details(&mut s, vec![item(1, 0, Some(5))]);
    s.request_detail("t", 1, DetailPart::ToolOutput);
    let asked = host.read(&mut s);
    host.reply(&mut s, asked[0].0, output_chunk(1, 5, 0, "abc", 3));
    assert!(matches!(s.take_changes().details[0].state, DetailState::Ready { .. }));
    s.open_thread("t".into());
    let update = s.take_changes().details.remove(0);
    assert_eq!((update.key.item, update.state), (1, DetailState::Outdated));
    // Closed: said too, and nothing more after.
    s.request_detail("t", 1, DetailPart::ToolOutput);
    let open = host.read(&mut s);
    host.reply(&mut s, open[0].0, transcript(vec![item(1, 0, Some(5))]));
    s.take_changes();
    s.close_thread("t");
    let updates = s.take_changes().details;
    assert!(updates.iter().all(|u| u.state == DetailState::Outdated), "{updates:?}");
}

#[test]
fn five_whole_details_past_the_cap_let_the_oldest_go() {
    let mut s = session(&[Feature::RichItems, Feature::ItemDetail]);
    let items = (1..=5).map(|id| item(id, id - 1, Some(5))).collect();
    let mut host = open_for_details(&mut s, items);
    let chunk = "x".repeat(proto::DETAIL_CHUNK);
    let total = proto::MAX_DETAIL as u64;
    for id in 1..=5 {
        s.request_detail("t", id, DetailPart::ToolOutput);
        let mut offset = 0;
        while offset < total {
            let asked = host.read(&mut s);
            host.reply(&mut s, asked[0].0, output_chunk(id, 5, offset, &chunk, total));
            offset += chunk.len() as u64;
        }
    }
    let updates = s.take_changes().details;
    let state = |id: u64| &updates.iter().find(|u| u.key.item == id).unwrap().state;
    // 40 MB loaded, 32 MB held: the first went, the last ones stay.
    assert_eq!(state(1), &DetailState::Outdated);
    assert!(matches!(state(5), DetailState::Ready { text, .. } if text.len() == total as usize));
    // Asked for again, the one let go loads anew.
    s.request_detail("t", 1, DetailPart::ToolOutput);
    assert_eq!(kinds(&host.read(&mut s)), ["item_detail"]);
}

#[test]
fn details_need_both_features_granted() {
    let mut s = session(&[Feature::RichItems, Feature::ItemDetail]);
    s.set_server(paths(), device());
    // An older host.
    let (mut host, _) = Host::connect(&mut s, &[]);
    s.open_thread("t".into());
    let open = host.read(&mut s);
    host.reply(&mut s, open[0].0, transcript(vec![item(1, 0, None)]));
    s.take_changes();
    s.request_detail("t", 1, DetailPart::ToolInput);
    assert!(host.read(&mut s).is_empty(), "never asks an older host");
    assert!(matches!(s.take_changes().details[0].state, DetailState::Failed(_)));
}

#[test]
fn the_extension_gets_what_the_session_doesnt_keep() {
    #[derive(Default)]
    struct Views {
        events: Vec<String>,
        replies: Vec<(u64, bool)>,
        welcomed: u32,
    }
    impl Extension for Views {
        fn welcome(&mut self, _: &str, _: Option<proto::Catalog>, out: &mut ExtOut) {
            self.welcomed += 1;
            let mount = Request::UnmountView { view: 1 };
            out.send(mount, Some(7));
        }
        fn event(&mut self, event: Event, out: &mut ExtOut) {
            self.events.push(format!("{event:?}"));
            out.changed();
        }
        fn reply(&mut self, tag: u64, result: ReplyResult, _: &mut ExtOut) {
            self.replies.push((tag, matches!(result, ReplyResult::Ok(_))));
        }
    }
    let options = Options {
        device_name: "Desk".into(),
        mode: proto::Mode::Full,
        hosts: proto::Hosts::Strict,
        features: Vec::new(),
    };
    let mut s = Session::new(options, Views::default());
    s.set_server(paths(), device());
    // `Host` drives a `Session<()>`; this one is driven by hand.
    let effects = s.take_effects();
    let conn = effects
        .iter()
        .find_map(|e| match e {
            Effect::Open { conn, .. } => Some(*conn),
            _ => None,
        })
        .unwrap();
    s.on_open(conn);
    let opening = frames(&s.take_effects()).remove(0);
    let (reply, mut channel) = HostOpening::read(&opening).unwrap().accept(TOKEN).unwrap();
    s.on_binary(conn, &reply);
    let mut said = |s: &mut Session<Views>, message: &ServerMessage| {
        for frame in channel.seal_json(message).unwrap() {
            s.on_binary(conn, &frame);
        }
    };
    let _ = s.take_effects();
    said(&mut s, &ServerMessage::Reply { id: 1, result: ReplyResult::Ok(welcome(&[])) });
    assert_eq!(s.ext().welcomed, 1);
    let sent = frames(&s.take_effects());
    assert_eq!(sent.len(), 1, "the extension's request went");
    said(&mut s, &ServerMessage::Reply { id: 2, result: ReplyResult::Ok(Response::Done) });
    assert_eq!(s.ext().replies, [(7, true)]);
    s.take_changes();
    let _ = s.take_effects();
    said(&mut s, &ServerMessage::Event(Event::CopyText { text: "x".into(), view: None }));
    assert_eq!(s.ext().events.len(), 1);
    assert!(s.take_effects().contains(&Effect::Wake));
}

/// A host that keeps breaking a rule the extension checks gets hung up on,
/// and waits longer each time: the Welcome between doesn't start it over.
#[test]
fn hang_ups_back_off_across_welcomes() {
    #[derive(Default)]
    struct Strict;
    impl Extension for Strict {
        fn event(&mut self, _: Event, out: &mut ExtOut) {
            out.hang_up("said two things");
        }
    }
    let options = Options {
        device_name: "Desk".into(),
        mode: proto::Mode::Full,
        hosts: proto::Hosts::Strict,
        features: Vec::new(),
    };
    let mut s = Session::new(options, Strict);
    s.set_server(paths(), device());
    let mut delays = Vec::new();
    for _ in 0..3 {
        let conn = s
            .take_effects()
            .iter()
            .find_map(|e| match e {
                Effect::Open { conn, .. } => Some(*conn),
                _ => None,
            })
            .expect("connects");
        s.on_open(conn);
        let opening = frames(&s.take_effects()).remove(0);
        let (reply, mut channel) = HostOpening::read(&opening).unwrap().accept(TOKEN).unwrap();
        s.on_binary(conn, &reply);
        // The hello's id (they count on across connections).
        let hello = frames(&s.take_effects())
            .iter()
            .find_map(|f| channel.open_json::<ClientMessage>(f).unwrap())
            .expect("a hello")
            .id;
        let mut said = |s: &mut Session<Strict>, message: &ServerMessage| {
            for frame in channel.seal_json(message).unwrap() {
                s.on_binary(conn, &frame);
            }
        };
        said(&mut s, &ServerMessage::Reply { id: hello, result: ReplyResult::Ok(welcome(&[])) });
        let _ = s.take_effects();
        said(&mut s, &ServerMessage::Event(Event::CopyText { text: "x".into(), view: None }));
        let effects = s.take_effects();
        assert!(effects.contains(&Effect::Close { conn }), "{effects:?}");
        let (timer, delay) = effects
            .iter()
            .find_map(|e| match e {
                Effect::SetTimer { timer, delay_ms } => Some((*timer, *delay_ms)),
                _ => None,
            })
            .expect("waits");
        delays.push(delay);
        s.on_timer(timer);
    }
    assert_eq!(delays, [1_000, 2_000, 4_000]);
}
