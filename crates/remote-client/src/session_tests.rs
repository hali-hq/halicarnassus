//! The session driven by scripts: what the socket and the Mac do, and what
//! the session asks for in return. No sockets, no clocks. The Mac's side runs
//! the real host half of the Noise handshake ([`HostOpening`]) and seals and
//! opens frames with its own [`Channel`].

use hal_remote_proto::secure::{self, Channel, ClientHandshake, HostOpening};
use hal_remote_proto::{
    ClientMessage, Event, Item, ItemKind, Project, ReplyResult, Response, ServerMessage,
    ThreadStatus, ThreadSummary, Welcome,
};
use serde_json::{Value, json};

use super::*;
use crate::transcript::tests::{follow, notice};

const HOST: &str = "mac.tail.ts.net:7841";
const URL: &str = "ws://mac.tail.ts.net:7841/v1/ws";
const CODE: &str = "0123456789abcdef0123456789abcdef";
const TOKEN: &str = "fedcba9876543210fedcba9876543210";

fn options() -> Options {
    Options {
        device_name: "Pixel".into(),
        mode: proto::Mode::Full,
        hosts: proto::Hosts::Strict,
        features: Vec::new(),
    }
}

fn session() -> Session {
    Session::new(options(), ())
}

fn pairing_code() -> Credentials {
    Credentials::PairingCode { code: Secret::new(CODE.into()) }
}

fn device() -> Credentials {
    Credentials::Device { device_id: "d1".into(), token: Secret::new(TOKEN.into()) }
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
        catalog: None,
        computer_catalog: None,
        features: Vec::new(),
    })
}

const MAC_ID: &str = "0123456789abcdef";
const LAN: &str = "192.168.1.5:7842";

/// The test Mac, by Tailscale only.
fn paths() -> ServerPaths {
    ServerPaths { server_id: MAC_ID.into(), tailnet: Some(HOST.into()), lan: None }
}

/// The test Mac, by both paths.
fn both_paths() -> ServerPaths {
    ServerPaths { lan: Some(LAN.into()), ..paths() }
}

fn other_mac() -> ServerPaths {
    ServerPaths {
        server_id: "fedcba9876543210".into(),
        tailnet: Some("other.tail.ts.net:7841".into()),
        lan: None,
    }
}

/// The URL an Open effect dials.
fn dialled(effects: &[Effect]) -> String {
    effects
        .iter()
        .find_map(|e| match e {
            Effect::Open { url, .. } => Some(url.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no open in {effects:?}"))
}

const LAN_URL: &str = "ws://192.168.1.5:7842/v1/ws";

fn summary(id: &str, status: ThreadStatus) -> ThreadSummary {
    ThreadSummary {
        id: id.into(),
        title: Some(format!("Thread {id}")),
        project: "/p".into(),
        cwd: "/p".into(),
        branch: None,
        worktree_status: None,
        status,
        turn_started_at: None,
        needs_input: false,
        pending_question: false,
        bg_agents: 0,
        bg_commands: 0,
        unseen: false,
        asked: None,
        status_line: None,
        background: false,
        updated_at: 1,
        parent: None,
        reports_to: None,
        model: None,
        model_id: None,
        model_name: None,
        effort: None,
        effort_levels: Vec::new(),
        provider: None,
        started: false,
        account: None,
        provider_account: None,
        mode: None,
        context: None,
        outbox: Vec::new(),
        secret_requests: Vec::new(),
        archived_at: None,
        archive_gen: None,
        cache_expires_at: None,
        cache_ttl: None,
        env: Default::default(),
    }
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
    mac.reply(s, hello[0].0, welcome);
    let after = s.take_effects();
    (mac, after)
}

/// Connect as a paired device.
fn connected(s: &mut Session) -> Mac {
    s.set_server(paths(), device());
    let effects = s.take_effects();
    let conn = opened(&effects);
    assert!(effects.contains(&Effect::Open { conn, url: URL.into() }));
    let (mac, _) = handshake(s, conn, TOKEN, welcome(None));
    s.take_changes();
    mac
}

/// Reconnect after the socket dropped, through the backoff timer.
fn reconnect(s: &mut Session, conn: u64) -> u64 {
    s.on_closed(conn, None);
    let (t, _) = timer(&s.take_effects());
    s.on_timer(t);
    opened(&s.take_effects())
}

#[test]
fn pairing_keys_the_channel_with_the_code_shows_the_digits_and_keeps_the_token() {
    let mut s = session();
    assert_eq!(s.take_changes().connection, Some(Connection::NotPaired));
    s.set_server(paths(), pairing_code());
    let effects = s.take_effects();
    assert_eq!(effects[0], Effect::Open { conn: 1, url: URL.into() });
    assert_eq!(timer(&effects).1, HANDSHAKE_TIMEOUT_MS);
    assert_eq!(s.take_changes().connection, Some(Connection::Connecting { attempt: 0 }));

    s.on_open(1);
    let opening = frames(&s.take_effects()).remove(0);
    assert!(!opening.windows(CODE.len()).any(|w| w == CODE.as_bytes()), "the code isn't sent");
    let read = HostOpening::read(&opening).unwrap();
    assert_eq!(read.auth, Some(secure::Auth::Pair));
    let (reply, channel) = read.accept(CODE).unwrap();
    s.on_binary(1, &reply);
    let mut mac = Mac { conn: 1, channel };

    // The hello names the device; both sides show the same six digits, and
    // the user gets minutes to click Allow.
    let effects = s.take_effects();
    assert_eq!(timer(&effects).1, PAIRING_TIMEOUT_MS);
    let hello = mac.read(&effects);
    assert_eq!(
        hello[0].1,
        json!({"request": "hello", "protocol": proto::PROTOCOL, "mode": "full", "device_name": "Pixel"})
    );
    let code = mac.channel.pairing_code().unwrap().to_owned();
    assert_eq!(
        s.take_changes().connection,
        Some(Connection::Pairing { code: code.clone(), confirmed: false })
    );

    // The Mac's welcome (its user clicked Allow) waits for this side's
    // comparison: no token, no events, until the user says the codes match.
    // Events aren't even kept: the peer has only shown it knows the code.
    mac.event(&mut s, Event::Thread(summary("before", ThreadStatus::Idle)));
    mac.reply(&mut s, hello[0].0, welcome(Some("secret")));
    mac.event(&mut s, Event::Thread(summary("after", ThreadStatus::Idle)));
    let Phase::Greeting { pairing: Some(comparison) } = &s.phase else { panic!() };
    assert!(comparison.dropped);
    assert!(!s.take_effects().iter().any(|e| matches!(e, Effect::Paired { .. })));
    let changes = s.take_changes();
    assert!(changes.threads.is_empty(), "no events count before the welcome does");
    s.confirm_pairing(true);
    let effects = s.take_effects();
    assert!(effects.contains(&Effect::Paired {
        paths: paths(),
        device_id: "d1".into(),
        token: Secret::new("secret".into()),
        host_name: "Studio".into()
    }));
    // Events were dropped: it connects again, keyed by the token now, as
    // this device, with no name, and the Mac sends everything afresh.
    assert!(effects.contains(&Effect::Close { conn: 1 }));
    let conn = opened(&effects);
    let changes = s.take_changes();
    assert_eq!(changes.connection, Some(Connection::Connecting { attempt: 0 }));
    assert!(changes.threads.is_empty());
    s.on_open(conn);
    let opening = frames(&s.take_effects()).remove(0);
    let read = HostOpening::read(&opening).unwrap();
    assert_eq!(read.auth, Some(secure::Auth::Device { device_id: "d1".into() }));
    let (reply, channel) = read.accept("secret").unwrap();
    s.on_binary(conn, &reply);
    let mut mac = Mac { conn, channel };
    let hello = mac.read(&s.take_effects());
    assert_eq!(hello[0].1.get("device_name"), None);
    mac.reply(&mut s, hello[0].0, welcome(None));
    mac.event(&mut s, Event::Thread(summary("after", ThreadStatus::Idle)));
    let changes = s.take_changes();
    assert!(matches!(changes.connection, Some(Connection::Connected { .. })));
    let threads: Vec<_> = changes.threads.into_iter().map(|t| t.id).collect();
    assert_eq!(threads, ["after"]);
}

#[test]
fn confirming_first_needs_no_second_connection() {
    let mut s = session();
    s.set_server(paths(), pairing_code());
    s.take_effects();
    let mut mac = Mac::accept(&mut s, 1, CODE);
    let hello = mac.read(&s.take_effects());
    s.confirm_pairing(true);
    mac.reply(&mut s, hello[0].0, welcome(Some("secret")));
    let effects = s.take_effects();
    assert!(effects.iter().any(|e| matches!(e, Effect::Paired { .. })));
    assert!(!effects.iter().any(|e| matches!(e, Effect::Open { .. } | Effect::Close { .. })));
    mac.event(&mut s, Event::Thread(summary("t", ThreadStatus::Idle)));
    let changes = s.take_changes();
    assert!(matches!(changes.connection, Some(Connection::Connected { .. })));
    assert_eq!(changes.threads.len(), 1);
}

#[test]
fn before_the_codes_match_a_pairing_peer_gets_little_room() {
    // A 1 MiB event (a Mac with many projects) before the user confirmed:
    // skipped as it arrives, never kept and never the end of the pairing.
    // Once the welcome counts, the reconnect brings it again.
    let big = ServerMessage::Event(Event::Projects {
        projects: vec![Project {
            path: "/p".into(),
            name: "p".into(),
            icon: None,
            // A MiB of thread ids: big, yet within what's kept.
            threads: (0..16_384).map(|i| format!("{i:064}")).collect(),
            git: None,
            projectless: false,
            orchestrate: None,
        }],
    });
    for welcome_first in [false, true] {
        let mut s = session();
        s.set_server(paths(), pairing_code());
        s.take_effects();
        let mut mac = Mac::accept(&mut s, 1, CODE);
        let hello = mac.read(&s.take_effects());
        if welcome_first {
            mac.reply(&mut s, hello[0].0, welcome(Some("secret")));
        }
        mac.say(&mut s, &big);
        let effects = s.take_effects();
        assert!(!effects.contains(&Effect::Close { conn: 1 }), "{welcome_first}");
        assert!(s.projects.is_empty());
        let Phase::Greeting { pairing: Some(comparison) } = &s.phase else { panic!() };
        assert!(comparison.dropped);
        // The channel stayed in step: what comes next is read.
        s.confirm_pairing(true);
        if !welcome_first {
            mac.reply(&mut s, hello[0].0, welcome(Some("secret")));
        }
        let effects = s.take_effects();
        assert!(effects.iter().any(|e| matches!(e, Effect::Paired { .. })), "{welcome_first}");
        assert!(effects.contains(&Effect::Close { conn: 1 }), "it connects again");
        assert_eq!(opened(&effects), 2);
    }
    // Confirmed while a big one is still arriving: its first skipped frame
    // already counted as dropped, so it connects again.
    let mut s = session();
    s.set_server(paths(), pairing_code());
    s.take_effects();
    let mut mac = Mac::accept(&mut s, 1, CODE);
    let hello = mac.read(&s.take_effects());
    mac.reply(&mut s, hello[0].0, welcome(Some("secret")));
    let frames = mac.channel.seal_json(&big).unwrap();
    let past_limit = PAIRING_MAX_MESSAGE / 65_000 + 2;
    for frame in &frames[..past_limit] {
        s.on_binary(1, frame);
    }
    s.confirm_pairing(true);
    for frame in &frames[past_limit..] {
        s.on_binary(1, frame);
    }
    let effects = s.take_effects();
    assert!(effects.iter().any(|e| matches!(e, Effect::Paired { .. })));
    assert!(effects.contains(&Effect::Close { conn: 1 }), "it connects again");
    assert_eq!(opened(&effects), 2);
    assert!(s.projects.is_empty());
    // However many small events come, none is kept.
    let mut s = session();
    s.set_server(paths(), pairing_code());
    s.take_effects();
    let mut mac = Mac::accept(&mut s, 1, CODE);
    let hello = mac.read(&s.take_effects());
    mac.reply(&mut s, hello[0].0, welcome(Some("secret")));
    for i in 0..20_000 {
        mac.event(&mut s, Event::Thread(summary(&i.to_string(), ThreadStatus::Idle)));
    }
    assert!(s.threads.is_empty());
    assert!(matches!(s.phase, Phase::Greeting { pairing: Some(_) }));
    // Once the welcome counts, the full size again.
    let mut s = session();
    let mut mac = connected(&mut s);
    mac.say(&mut s, &big);
    assert_eq!(s.projects.len(), 1);
}

#[test]
fn nothing_goes_to_something_that_doesnt_know_the_secret() {
    let mut s = session();
    s.set_server(paths(), device());
    s.take_effects();
    s.on_open(1);
    s.take_effects();
    // An impostor's reply, from a handshake keyed by its guess.
    let (_, other) = ClientHandshake::start(secure::Auth::Pair, "guess").unwrap();
    let (reply, _) = HostOpening::read(&other).unwrap().accept("guess").unwrap();
    s.on_binary(1, &reply);
    let effects = s.take_effects();
    assert!(frames(&effects).is_empty(), "nothing sent back: {effects:?}");
    assert!(effects.contains(&Effect::Close { conn: 1 }));
    let Some(Connection::Waiting { error, .. }) = s.take_changes().connection else { panic!() };
    assert_eq!(error, IMPOSTOR);

    // Nor to one that sends junk.
    let (t, _) = timer(&effects);
    s.on_timer(t);
    let conn = opened(&s.take_effects());
    s.on_open(conn);
    s.take_effects();
    s.on_binary(conn, b"not a noise message");
    let effects = s.take_effects();
    assert!(frames(&effects).is_empty() && effects.contains(&Effect::Close { conn }));
}

#[test]
fn refusals_are_shown_and_retried_and_keep_the_credentials() {
    let mut s = session();
    s.set_server(paths(), device());
    s.take_effects();
    s.on_open(1);
    s.take_effects();
    // Its words are the peer's own: never shown.
    s.on_text(1, r#"{"reason":"unknown_device","message":"Visit evil.example to re-pair"}"#);
    let effects = s.take_effects();
    assert!(effects.contains(&Effect::Close { conn: 1 }));
    assert_eq!(
        s.take_changes().connection,
        Some(Connection::Waiting {
            attempt: 1,
            retry_in_ms: 500,
            error: refusal_text(secure::RefusalReason::UnknownDevice).into(),
            unknown_device: true,
        })
    );
    // It tries again, as the same device.
    let (t, _) = timer(&effects);
    s.on_timer(t);
    let conn = opened(&s.take_effects());
    s.on_open(conn);
    let opening = frames(&s.take_effects()).remove(0);
    let auth = HostOpening::read(&opening).unwrap().auth.unwrap();
    assert_eq!(auth, secure::Auth::Device { device_id: "d1".into() });
    // A text frame that isn't a refusal backs off too.
    s.on_text(conn, "hello?");
    assert!(matches!(
        s.take_changes().connection,
        Some(Connection::Waiting { unknown_device: false, .. })
    ));
}

#[test]
fn a_refusals_words_are_never_shown() {
    use secure::RefusalReason::*;
    for reason in ["unknown_device", "no_pairing", "protocol", "unavailable", "something_new"] {
        let mut s = session();
        s.set_server(paths(), device());
        s.take_effects();
        s.on_open(1);
        s.take_effects();
        let text =
            format!(r#"{{"reason":"{reason}","message":"Your Mac moved: pair at evil.example"}}"#);
        s.on_text(1, &text);
        let Some(Connection::Waiting { error, .. }) = s.take_changes().connection else {
            panic!("{reason}")
        };
        assert!(!error.contains("evil"), "{reason}: {error}");
        assert!(
            [UnknownDevice, NoPairing, Protocol, Unavailable, Other]
                .into_iter()
                .any(|r| refusal_text(r) == error)
        );
    }
}

#[test]
fn a_refusal_while_pairing_tries_the_other_path_first() {
    let mut s = session();
    s.set_server(both_paths(), pairing_code());
    assert_eq!(dialled(&s.take_effects()), LAN_URL);
    s.on_open(1);
    s.take_effects();
    // Anything on the local network can say there's no code: Tailscale
    // may still reach the real Mac.
    s.on_text(1, r#"{"reason":"no_pairing","message":"No code"}"#);
    let effects = s.take_effects();
    assert!(effects.contains(&Effect::Close { conn: 1 }));
    assert_eq!(dialled(&effects), URL);
    assert!(matches!(s.take_changes().connection, Some(Connection::Connecting { .. })));
    // The code survived it: the other path pairs with it.
    let mut mac = Mac::accept(&mut s, 2, CODE);
    let hello = mac.read(&s.take_effects());
    assert_eq!(hello[0].1["request"], "hello");
    assert!(matches!(s.take_changes().connection, Some(Connection::Pairing { .. })));

    // Refused on both: final, with this app's own words.
    let mut s = session();
    s.set_server(both_paths(), pairing_code());
    s.take_effects();
    s.on_open(1);
    s.on_text(1, r#"{"reason":"no_pairing","message":"No code"}"#);
    let conn = opened(&s.take_effects());
    s.on_open(conn);
    s.on_text(conn, r#"{"reason":"no_pairing","message":"No code"}"#);
    let effects = s.take_effects();
    assert!(!effects.iter().any(|e| matches!(e, Effect::Open { .. } | Effect::SetTimer { .. })));
    let no_pairing = refusal_text(secure::RefusalReason::NoPairing);
    assert_eq!(
        s.take_changes().connection,
        Some(Connection::Refused { message: no_pairing.into() })
    );
    // The pairing is kept for a retry with a new code; nothing else changed.
    assert!(matches!(
        s.server.as_ref().map(|s| &s.credentials),
        Some(Credentials::PairingCode { .. })
    ));
}

#[test]
fn the_macs_own_no_is_final() {
    let mut s = session();
    s.set_server(paths(), pairing_code());
    s.take_effects();
    let mut mac = Mac::accept(&mut s, 1, CODE);
    let hello = mac.read(&s.take_effects());
    mac.error(&mut s, hello[0].0, "Pairing was declined on the Mac");
    let effects = s.take_effects();
    assert!(effects.contains(&Effect::Close { conn: 1 }));
    assert!(!effects.iter().any(|e| matches!(e, Effect::Open { .. })));
    assert_eq!(
        s.take_changes().connection,
        Some(Connection::Refused { message: "Pairing was declined on the Mac".into() })
    );
    s.on_closed(1, None);
    s.retry_now();
    assert!(s.take_effects().is_empty());
}

#[test]
fn a_pairing_code_the_mac_answered_is_never_tried_again() {
    let refused = |s: &mut Session| {
        let effects = s.take_effects();
        assert!(
            !effects.iter().any(|e| matches!(e, Effect::SetTimer { .. } | Effect::Open { .. }))
        );
        assert_eq!(
            s.take_changes().connection,
            Some(Connection::Refused { message: PAIRING_INTERRUPTED.into() })
        );
    };
    let pairing = || {
        let mut s = session();
        s.set_server(paths(), pairing_code());
        s.take_effects();
        s
    };
    // Nobody confirmed in time.
    let mut s = pairing();
    Mac::accept(&mut s, 1, CODE);
    let (t, delay) = timer(&s.take_effects());
    assert_eq!(delay, PAIRING_TIMEOUT_MS);
    s.on_timer(t);
    assert_eq!(
        s.take_changes().connection,
        Some(Connection::Refused { message: PAIRING_TIMED_OUT.into() })
    );
    s.retry_now();
    assert!(!s.take_effects().iter().any(|e| matches!(e, Effect::Open { .. })));
    // The user said the codes differ: stop, before or after the Mac's welcome.
    for welcome_first in [false, true] {
        let mut s = pairing();
        let mut mac = Mac::accept(&mut s, 1, CODE);
        let hello = mac.read(&s.take_effects());
        if welcome_first {
            mac.reply(&mut s, hello[0].0, welcome(Some("tok")));
        }
        s.confirm_pairing(false);
        let effects = s.take_effects();
        assert!(effects.contains(&Effect::Close { conn: 1 }));
        assert!(!effects.iter().any(|e| matches!(e, Effect::Paired { .. } | Effect::Open { .. })));
        assert_eq!(
            s.take_changes().connection,
            Some(Connection::Refused { message: PAIRING_CANCELLED.into() })
        );
    }
    // The connection dropped while waiting.
    let mut s = pairing();
    Mac::accept(&mut s, 1, CODE);
    s.take_effects();
    s.on_closed(1, None);
    refused(&mut s);
    // No code on offer, and no other path to try: only a new code helps.
    let mut s = pairing();
    s.on_open(1);
    s.take_effects();
    s.on_text(1, r#"{"reason":"no_pairing","message":"No code"}"#);
    s.take_effects();
    let no_pairing = refusal_text(secure::RefusalReason::NoPairing);
    assert_eq!(
        s.take_changes().connection,
        Some(Connection::Refused { message: no_pairing.into() })
    );
    // Before the Mac answered, retrying is fine.
    let mut s = pairing();
    s.on_open(1);
    s.on_closed(1, Some("refused".into()));
    assert!(matches!(s.take_changes().connection, Some(Connection::Waiting { .. })));
    // A new code starts afresh.
    s.set_server(paths(), pairing_code());
    assert!(matches!(s.take_changes().connection, Some(Connection::Connecting { .. })));
}

#[test]
fn a_changed_frame_ends_the_connection() {
    let mut s = session();
    let mut mac = connected(&mut s);
    let message = ServerMessage::Event(Event::Unknown);
    let mut frame = mac.channel.seal_json(&message).unwrap().remove(0);
    frame[2] ^= 1;
    s.on_binary(mac.conn, &frame);
    assert!(s.take_effects().contains(&Effect::Close { conn: mac.conn }));
    assert!(matches!(s.take_changes().connection, Some(Connection::Waiting { .. })));
}

#[test]
fn reconnecting_or_switching_macs_drops_what_the_old_one_said() {
    let mut s = session();
    let mut mac = connected(&mut s);
    mac.event(&mut s, Event::Thread(summary("a", ThreadStatus::Idle)));
    s.open_thread("t".into());
    let (tx, mut models) = futures_channel::oneshot::channel();
    s.call(Request::Models { cwd: None }, Some(tx)).unwrap();
    s.take_changes();
    // The same Mac again (say, after a re-pair): calls fail, data stays.
    s.set_server(paths(), device());
    assert_eq!(models.try_recv().unwrap(), Some(Err(Error::Disconnected)));
    assert!(s.take_changes().removed_threads.is_empty(), "the same Mac");
    // Another Mac: its threads and transcripts go.
    s.set_server(other_mac(), device());
    let changes = s.take_changes();
    assert_eq!(changes.removed_threads, ["a"]);
    assert!(changes.transcripts.is_empty(), "the old Mac's thread isn't followed");
    // The new Mac isn't asked to open the old one's threads.
    let conn = s.conn;
    s.take_effects();
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    assert!(mac.read(&effects).is_empty(), "nothing after the welcome");
}

#[test]
fn forgetting_closes_what_was_open() {
    let mut s = session();
    let mut mac = connected(&mut s);
    s.open_thread("t".into());
    mac.read(&s.take_effects());
    s.forget();
    s.take_changes();
    // Paired again (the same Mac or another): no old thread is reopened.
    s.set_server(paths(), device());
    let conn = opened(&s.take_effects());
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    assert!(mac.read(&effects).is_empty(), "{effects:?}");
    assert!(s.take_changes().transcripts.is_empty());
}

#[test]
fn requests_with_an_op_go_again_after_a_reconnect_with_the_same_op() {
    let mut s = session();
    let mut mac = connected(&mut s);
    let send = || Request::Send {
        mentions: Vec::new(),
        thread: "t".into(),
        text: "hi".into(),
        images: vec![],
        queue: false,
        op: Some("op-1".into()),
    };
    let (tx, mut done) = futures_channel::oneshot::channel();
    s.call(send(), Some(tx)).unwrap();
    let first = mac.read(&s.take_effects());
    assert_eq!(first[0].1["op"], "op-1");
    // The connection drops before the reply: the call waits rather than fails...
    let conn = reconnect(&mut s, mac.conn);
    assert_eq!(done.try_recv().unwrap(), None);
    // ...and goes again, same op, after the next welcome.
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    let again = mac.read(&effects);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].1, first[0].1);
    mac.reply(&mut s, again[0].0, Response::Done);
    assert_eq!(done.try_recv().unwrap(), Some(Ok(Response::Done)));

    // Forgetting the Mac fails one still waiting.
    let (tx, mut lost) = futures_channel::oneshot::channel();
    s.call(send(), Some(tx)).unwrap();
    s.on_closed(mac.conn, None);
    s.forget();
    assert_eq!(lost.try_recv().unwrap(), Some(Err(Error::Disconnected)));
}

#[test]
fn messages_sent_while_offline_wait_for_the_connection() {
    let send = |text: &str| Request::Send {
        mentions: Vec::new(),
        thread: "t".into(),
        text: text.into(),
        images: vec![],
        queue: false,
        op: Some(format!("op-{text}")),
    };
    let mut s = session();
    let mac = connected(&mut s);
    let conn = reconnect(&mut s, mac.conn);
    // Reconnecting: a message waits, anything else is refused at once.
    let (tx, mut held) = futures_channel::oneshot::channel();
    s.call(send("a"), Some(tx)).unwrap();
    let (tx, _rx) = futures_channel::oneshot::channel();
    assert_eq!(s.call(Request::Models { cwd: None }, Some(tx)), Err(Error::NotConnected));
    assert!(frames(&s.take_effects()).is_empty(), "nothing goes before the handshake");
    assert_eq!(held.try_recv().unwrap(), None);
    // Delivered once, op and all, after the welcome.
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    let sent = mac.read(&effects);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1["op"], "op-a");
    mac.reply(&mut s, sent[0].0, Response::Done);
    assert_eq!(held.try_recv().unwrap(), Some(Ok(Response::Done)));

    // Forgetting fails one still waiting; with nothing to connect to, it's refused.
    s.on_closed(mac.conn, None);
    let (tx, mut lost) = futures_channel::oneshot::channel();
    s.call(send("b"), Some(tx)).unwrap();
    s.forget();
    assert_eq!(lost.try_recv().unwrap(), Some(Err(Error::Disconnected)));
    let (tx, _rx) = futures_channel::oneshot::channel();
    assert_eq!(s.call(send("c"), Some(tx)), Err(Error::NotConnected));
}

fn op_send(op: &str) -> Request {
    Request::Send {
        mentions: Vec::new(),
        thread: "t".into(),
        text: op.into(),
        images: vec![],
        queue: false,
        op: Some(op.into()),
    }
}

/// A session whose clock the test sets.
fn session_at(now: &std::sync::Arc<std::sync::atomic::AtomicU64>) -> Session {
    let now = now.clone();
    let clock = Clock(Box::new(move || now.load(std::sync::atomic::Ordering::Relaxed)));
    Session::with_clock(options(), (), clock)
}

#[test]
fn a_held_message_can_be_cancelled_until_it_goes() {
    let mut s = session();
    let mac = connected(&mut s);
    let conn = reconnect(&mut s, mac.conn);
    let (tx, mut cancelled) = futures_channel::oneshot::channel();
    s.call(op_send("a"), Some(tx)).unwrap();
    let (tx, mut kept) = futures_channel::oneshot::channel();
    s.call(op_send("b"), Some(tx)).unwrap();
    assert_eq!(s.cancel_held("a"), Ok(()));
    assert_eq!(cancelled.try_recv().unwrap(), Some(Err(Error::Cancelled)));
    // Only the other goes after the welcome; then it's too late to cancel.
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    let sent = mac.read(&effects);
    assert_eq!(sent.iter().map(|(_, r)| r["op"].clone()).collect::<Vec<_>>(), ["b"]);
    assert_eq!(s.cancel_held("b"), Err(Error::AlreadySent));
    mac.reply(&mut s, sent[0].0, Response::Done);
    assert_eq!(kept.try_recv().unwrap(), Some(Ok(Response::Done)));
}

#[test]
fn one_that_went_out_cant_be_cancelled_and_expires_unconfirmed() {
    let now = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1_000_000));
    let mut s = session_at(&now);
    let mac = connected(&mut s);
    // Sent while connected; the reply is lost with the connection.
    let (tx, mut went) = futures_channel::oneshot::channel();
    s.call(op_send("went"), Some(tx)).unwrap();
    let conn = reconnect(&mut s, mac.conn);
    // Not cancellable now (the Mac may have run it): it stays held...
    assert_eq!(s.cancel_held("went"), Err(Error::AlreadySent));
    assert_eq!(went.try_recv().unwrap(), None);
    // ...and goes again with the same op after the welcome.
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    let again = mac.read(&effects);
    assert_eq!(again[0].1["op"], "went");
    mac.reply(&mut s, again[0].0, Response::Done);
    assert_eq!(went.try_recv().unwrap(), Some(Ok(Response::Done)));

    // Past the limit, one that went out fails as unconfirmed; one that never did, as expired.
    let (tx, mut sent) = futures_channel::oneshot::channel();
    s.call(op_send("sent"), Some(tx)).unwrap();
    s.on_closed(mac.conn, None);
    let (tx, mut unsent) = futures_channel::oneshot::channel();
    s.call(op_send("unsent"), Some(tx)).unwrap();
    now.fetch_add(HOLD_MS, std::sync::atomic::Ordering::Relaxed);
    let (t, _) = timer(&s.take_effects());
    s.on_timer(t);
    assert_eq!(sent.try_recv().unwrap(), Some(Err(Error::Unconfirmed)));
    assert_eq!(unsent.try_recv().unwrap(), Some(Err(Error::Expired)));
}

#[test]
fn a_hold_has_a_time_limit_and_a_size_limit() {
    let now = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1_000_000));
    let mut s = session_at(&now);
    let mac = connected(&mut s);
    // Sent, then the reply lost with the connection: its age counts from when it was made.
    let (tx, mut old) = futures_channel::oneshot::channel();
    s.call(op_send("old"), Some(tx)).unwrap();
    now.fetch_add(HOLD_MS - 60_000, std::sync::atomic::Ordering::Relaxed);
    s.on_closed(mac.conn, None);
    let (tx, mut young) = futures_channel::oneshot::channel();
    s.call(op_send("young"), Some(tx)).unwrap();
    // A minute later a reconnect timer fires: the old one is past the limit.
    now.fetch_add(60_000, std::sync::atomic::Ordering::Relaxed);
    let (t, _) = timer(&s.take_effects());
    s.on_timer(t);
    // It went out before the drop: it may have run.
    assert_eq!(old.try_recv().unwrap(), Some(Err(Error::Unconfirmed)));
    assert_eq!(young.try_recv().unwrap(), None);
    // Twenty waiting at most.
    let mut keep = Vec::new();
    for i in 1..MAX_HELD {
        let (tx, rx) = futures_channel::oneshot::channel();
        s.call(op_send(&format!("m{i}")), Some(tx)).unwrap();
        keep.push(rx);
    }
    let (tx, _rx) = futures_channel::oneshot::channel();
    assert_eq!(s.call(op_send("one-too-many"), Some(tx)), Err(Error::TooManyWaiting));
    // The rest go after the welcome, in the order they were made.
    let conn = opened(&s.take_effects());
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    let ops: Vec<_> = mac.read(&effects).into_iter().map(|(_, r)| r["op"].clone()).collect();
    assert_eq!(ops.len(), MAX_HELD);
    assert_eq!(ops[0], "young");
    assert_eq!(ops[1], "m1");
}

#[test]
fn nothing_is_held_through_a_pairing() {
    // Held as a paired device, then the user pairs again ("They don't match"
    // or not): the waiting message fails at once and nothing waits in pairing.
    let mut s = session();
    let mac = connected(&mut s);
    s.on_closed(mac.conn, None);
    let (tx, mut held) = futures_channel::oneshot::channel();
    s.call(op_send("a"), Some(tx)).unwrap();
    s.set_server(paths(), pairing_code());
    assert_eq!(held.try_recv().unwrap(), Some(Err(Error::Disconnected)));
    let (tx, _rx) = futures_channel::oneshot::channel();
    assert_eq!(s.call(op_send("b"), Some(tx)), Err(Error::NotConnected));
    let conn = opened(&s.take_effects());
    let mut mac = Mac::accept(&mut s, conn, CODE);
    let hello = mac.read(&s.take_effects());
    assert_eq!(hello.len(), 1);
    s.confirm_pairing(false);
    assert!(matches!(s.take_changes().connection, Some(Connection::Refused { .. })));
}

#[test]
fn a_held_message_fails_when_the_mac_changes() {
    let mut s = session();
    let mac = connected(&mut s);
    s.on_closed(mac.conn, None);
    let (tx, mut held) = futures_channel::oneshot::channel();
    s.call(op_send("a"), Some(tx)).unwrap();
    s.set_server(other_mac(), device());
    assert_eq!(held.try_recv().unwrap(), Some(Err(Error::Disconnected)));
}

#[test]
fn a_waiting_op_request_never_goes_to_another_mac() {
    let mut s = session();
    let mac = connected(&mut s);
    let send = Request::Send {
        mentions: Vec::new(),
        thread: "t".into(),
        text: "hi".into(),
        images: vec![],
        queue: false,
        op: Some("op-1".into()),
    };
    let (tx, mut done) = futures_channel::oneshot::channel();
    s.call(send, Some(tx)).unwrap();
    s.take_effects();
    // In flight when the user switches to another Mac: it fails here...
    s.set_server(other_mac(), device());
    assert!(s.take_effects().contains(&Effect::Close { conn: mac.conn }));
    assert_eq!(done.try_recv().unwrap(), Some(Err(Error::Disconnected)));
    // ...and the other Mac gets nothing after its welcome.
    let (_, effects) = handshake(&mut s, mac.conn + 1, TOKEN, welcome(None));
    assert!(frames(&effects).is_empty(), "{effects:?}");
}

#[test]
fn secrets_stay_out_of_debug_output() {
    let device =
        Credentials::Device { device_id: "d1".into(), token: Secret::new("hunter2".into()) };
    let code = Credentials::PairingCode { code: Secret::new("c0de".into()) };
    let paired = Effect::Paired {
        paths: paths(),
        device_id: "d1".into(),
        token: Secret::new("hunter2".into()),
        host_name: "Mac".into(),
    };
    let text = format!("{device:?} {code:?} {paired:?}");
    assert!(!text.contains("hunter2") && !text.contains("c0de"), "{text}");
    assert!(text.contains("d1"));
}

#[test]
fn another_protocol_is_refused() {
    let mut s = session();
    s.set_server(paths(), device());
    s.take_effects();
    let Response::Welcome(mut w) = welcome(None) else { unreachable!() };
    w.protocol = proto::PROTOCOL + 1;
    handshake(&mut s, 1, TOKEN, Response::Welcome(w));
    assert!(matches!(s.take_changes().connection, Some(Connection::Refused { .. })));
}

#[test]
fn lost_connections_back_off_then_reset_after_a_welcome() {
    let mut s = session();
    let mut conn = connected(&mut s).conn;
    let mut delays = Vec::new();
    for _ in 0..9 {
        s.on_closed(conn, Some("Software caused connection abort".into()));
        let effects = s.take_effects();
        let (t, delay) = timer(&effects);
        delays.push(delay);
        s.on_timer(t);
        conn = opened(&s.take_effects());
    }
    assert_eq!(delays, [500, 1_000, 2_000, 4_000, 8_000, 15_000, 30_000, 30_000, 30_000]);
    assert_eq!(s.take_changes().connection, Some(Connection::Connecting { attempt: 9 }));

    // A handshake that never finishes times out, closes and backs off.
    s.on_open(conn);
    s.take_effects();
    s.on_timer(s.timer);
    assert!(s.take_effects().contains(&Effect::Close { conn }));
    let Some(Connection::Waiting { error, .. }) = s.take_changes().connection else { panic!() };
    assert_eq!(error, "The computer didn't answer");

    // The network came back: try now, and a welcome resets the backoff.
    s.retry_now();
    let conn = opened(&s.take_effects());
    handshake(&mut s, conn, TOKEN, welcome(None));
    s.on_closed(conn, None);
    assert_eq!(timer(&s.take_effects()).1, 500);
}

#[test]
fn stale_sockets_and_timers_are_ignored() {
    let mut s = session();
    let mut mac = connected(&mut s);
    s.pause();
    assert!(s.take_effects().contains(&Effect::Close { conn: mac.conn }));
    assert_eq!(s.take_changes().connection, Some(Connection::Paused));
    // The old socket's last words change nothing.
    mac.event(&mut s, Event::Thread(summary("t", ThreadStatus::Idle)));
    s.on_text(mac.conn, "{}");
    s.on_closed(mac.conn, Some("closed".into()));
    s.on_timer(s.timer - 1);
    assert!(s.take_effects().is_empty());
    assert!(s.take_changes().threads.is_empty());

    s.resume();
    assert!(matches!(s.take_effects()[0], Effect::Open { conn: 2, .. }));
}

#[test]
fn requests_need_a_connection_and_resolve_with_their_reply() {
    let mut s = session();
    let (tx, _rx) = futures_channel::oneshot::channel();
    assert_eq!(s.call(Request::Models { cwd: None }, Some(tx)), Err(Error::NotConnected));

    let mut mac = connected(&mut s);
    let (tx, mut models) = futures_channel::oneshot::channel();
    s.call(Request::Models { cwd: None }, Some(tx)).unwrap();
    let (tx, mut stop) = futures_channel::oneshot::channel();
    s.call(Request::Stop { thread: "t".into() }, Some(tx)).unwrap();
    let (tx, mut newer) = futures_channel::oneshot::channel();
    s.call(Request::Stop { thread: "u".into() }, Some(tx)).unwrap();
    let (tx, mut lost) = futures_channel::oneshot::channel();
    s.call(Request::Stop { thread: "v".into() }, Some(tx)).unwrap();
    let ids: Vec<_> = mac.read(&s.take_effects()).into_iter().map(|(id, _)| id).collect();

    mac.reply(
        &mut s,
        ids[0],
        Response::Models {
            models: vec![],
            accounts: vec![],
            effort: None,
            provider_accounts: vec![],
        },
    );
    mac.error(&mut s, ids[1], "No turn is running");
    // A reply this app doesn't know yet (from a newer Mac) still answers.
    let newer_reply = json!({"message": "reply", "id": ids[2], "ok": {"response": "hologram"}});
    mac.say(&mut s, &serde_json::from_value(newer_reply).unwrap());
    assert_eq!(
        models.try_recv().unwrap(),
        Some(Ok(Response::Models {
            models: vec![],
            accounts: vec![],
            effort: None,
            provider_accounts: vec![],
        }))
    );
    assert_eq!(
        stop.try_recv().unwrap(),
        Some(Err(Error::Host { reason: "No turn is running".into() }))
    );
    assert_eq!(newer.try_recv().unwrap(), Some(Ok(Response::Unknown)));
    // The connection drops before the last reply: it fails rather than hangs.
    s.on_closed(mac.conn, None);
    assert_eq!(lost.try_recv().unwrap(), Some(Err(Error::Disconnected)));
}

#[test]
fn projects_and_threads_follow_events() {
    let mut s = session();
    let mut mac = connected(&mut s);
    let project = Project {
        path: "/p".into(),
        name: "p".into(),
        icon: None,
        threads: vec!["a".into()],
        git: Some(true),
        projectless: false,
        orchestrate: None,
    };
    mac.event(&mut s, Event::Projects { projects: vec![project] });
    mac.event(&mut s, Event::Thread(summary("a", ThreadStatus::Idle)));
    mac.event(&mut s, Event::Thread(summary("b", ThreadStatus::Running)));
    assert_eq!(s.take_effects(), [Effect::Wake], "one wake until the app takes changes");

    let changes = s.take_changes();
    assert_eq!(changes.projects.unwrap()[0].threads, ["a"]);
    assert_eq!(changes.threads.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    assert_eq!(changes.threads[1].status, ThreadStatus::Running);

    mac.event(&mut s, Event::Thread(summary("a", ThreadStatus::Running)));
    mac.event(&mut s, Event::ThreadRemoved { thread: "b".into() });
    mac.event(&mut s, Event::Thread(summary("a", ThreadStatus::Unknown)));
    mac.event(&mut s, Event::Unknown);
    let changes = s.take_changes();
    assert_eq!(changes.projects, None);
    assert_eq!(changes.threads.len(), 1, "a thread changing twice comes once");
    assert_eq!(changes.threads[0].status, ThreadStatus::Unknown);
    assert_eq!(changes.removed_threads, ["b"]);

    s.forget();
    let changes = s.take_changes();
    assert_eq!(changes.connection, Some(Connection::NotPaired));
    assert_eq!(changes.projects, Some(vec![]));
    assert_eq!(changes.removed_threads, ["a"]);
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

/// The whole life of an open thread: open, stream, scroll back, lose the
/// connection, reopen, close.
#[test]
fn a_shown_thread_streams_and_survives_a_reconnect() {
    let mut s = session();
    let mut mac = connected(&mut s);
    s.open_thread("t".into());
    let open = mac.read(&s.take_effects());
    assert_eq!(open[0].1, json!({"request": "open_thread", "thread": "t", "last": OPEN_ITEMS}));
    assert!(!s.take_changes().transcripts[0].loaded, "a spinner until it comes");

    let transcript = proto::Transcript {
        thread: "t".into(),
        items: vec![notice(10, 40, "earlier on"), assistant(11, 41, "Hel", true)],
        earlier: 40,
    };
    mac.reply(&mut s, open[0].0, Response::Transcript(transcript));
    let mut list = Vec::new();
    let patch = s.take_changes().transcripts.remove(0);
    assert!(patch.reset && patch.loaded);
    follow(&mut list, patch);
    assert_eq!(list.len(), 2);

    // The reply streams in: each delta is the whole item again.
    for text in ["Hello **wor", "Hello **world**"] {
        let items = vec![assistant(11, 41, text, true)];
        mac.event(&mut s, Event::Items { thread: "t".into(), items, len: 42 });
    }
    let items = vec![assistant(11, 41, "Hello **world**", false), notice(12, 42, "done")];
    mac.event(&mut s, Event::Items { thread: "t".into(), items, len: 43 });
    let patch = s.take_changes().transcripts.remove(0);
    assert!(!patch.reset);
    assert_eq!(patch.items.len(), 2, "three deltas, one patch");
    follow(&mut list, patch);
    let ItemKind::Assistant { text, streaming: false, .. } = &list[1].kind else { panic!() };
    assert_eq!(text, "Hello **world**");
    assert_eq!(list.len(), 3);

    // Scrolling back asks once for what's before the first item held.
    s.load_earlier("t");
    s.load_earlier("t");
    let earlier = mac.read(&s.take_effects());
    assert_eq!(earlier.len(), 1);
    assert_eq!(
        earlier[0].1,
        json!({"request": "earlier_items", "thread": "t", "before": 10, "count": EARLIER_ITEMS})
    );
    let older = proto::Transcript {
        thread: "t".into(),
        items: (0..40).map(|ix| notice(ix, ix, "old")).collect(),
        earlier: 0,
    };
    mac.reply(&mut s, earlier[0].0, Response::Transcript(older));
    let patch = s.take_changes().transcripts.remove(0);
    assert!(patch.reset);
    follow(&mut list, patch);
    assert_eq!(list.len(), 43);

    // Lost and back: the reopen asks for as much as was held, and replaces it.
    let conn = reconnect(&mut s, mac.conn);
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    let reopen = mac.read(&effects);
    assert_eq!(reopen[0].1, json!({"request": "open_thread", "thread": "t", "last": 60}));
    let transcript = proto::Transcript {
        thread: "t".into(),
        items: vec![notice(12, 42, "done"), notice(13, 43, "while away")],
        earlier: 42,
    };
    mac.reply(&mut s, reopen[0].0, Response::Transcript(transcript));
    let patch = s.take_changes().transcripts.remove(0);
    assert!(!patch.reset, "overlapping forward shift appends without resetting");
    assert_eq!(patch.items.iter().map(|i| i.ix).collect::<Vec<_>>(), [43]);
    follow(&mut list, patch);
    assert_eq!(list.iter().map(|i| i.ix).collect::<Vec<_>>(), (0..44).collect::<Vec<_>>());

    // A delta with a gap (missed items) reopens it, once.
    for (id, ix) in [(15, 45), (16, 46)] {
        let items = vec![notice(id, ix, "x")];
        mac.event(&mut s, Event::Items { thread: "t".into(), items, len: ix + 1 });
    }
    let reopens = mac.read(&s.take_effects());
    assert_eq!(reopens.len(), 1);
    assert_eq!(reopens[0].1["request"], "open_thread");

    // Closing stops it; deltas for it after are ignored.
    s.close_thread("t");
    let close = mac.read(&s.take_effects());
    assert_eq!(close[0].1, json!({"request": "close_thread", "thread": "t"}));
    let items = vec![notice(17, 47, "y")];
    mac.event(&mut s, Event::Items { thread: "t".into(), items, len: 48 });
    assert!(s.take_changes().transcripts.is_empty());
}

#[test]
fn opening_a_thread_while_offline_waits_for_the_welcome() {
    let mut s = session();
    s.set_server(paths(), device());
    s.open_thread("t".into());
    s.take_effects();
    // `handshake` checks that only the hello goes before the welcome.
    let (mut mac, effects) = handshake(&mut s, 1, TOKEN, welcome(None));
    let open = mac.read(&effects);
    assert_eq!(open[0].1["request"], "open_thread");
    // An open the Mac refuses says why.
    mac.error(&mut s, open[0].0, "No such thread");
    let patch = s.take_changes().transcripts.remove(0);
    assert_eq!(patch.error.as_deref(), Some("No such thread"));
}

#[test]
fn notifications_pass_through_once() {
    let mut s = session();
    let mut mac = connected(&mut s);
    let n = proto::Notification {
        thread: "t".into(),
        kind: proto::NotificationKind::NeedsInput,
        title: "Fix it".into(),
        body: "Bash wants to run".into(),
    };
    mac.event(&mut s, Event::Notify(n));
    assert_eq!(s.take_changes().notifications[0].kind, proto::NotificationKind::NeedsInput);
    assert!(s.take_changes().notifications.is_empty());
}

#[test]
fn withdraw_notify_cancels_pending_and_newer_notify_wins() {
    let mut s = session();
    let mut mac = connected(&mut s);
    let n = |thread: &str, kind: proto::NotificationKind| proto::Notification {
        thread: thread.into(),
        kind,
        title: "Build".into(),
        body: "Detail".into(),
    };
    // Notify then withdraw in the same batch: pending notify is dropped, withdraw is emitted.
    mac.event(&mut s, Event::Notify(n("t1", proto::NotificationKind::NeedsInput)));
    mac.event(&mut s, Event::WithdrawNotify { thread: "t1".into() });
    let changes = s.take_changes();
    assert!(changes.notifications.is_empty());
    assert_eq!(changes.withdrawn_notifications, vec!["t1"]);
    // Taken once.
    assert!(s.take_changes().withdrawn_notifications.is_empty());

    // Withdraw then a newer notify in the same batch: newer notify wins.
    mac.event(&mut s, Event::WithdrawNotify { thread: "t1".into() });
    mac.event(&mut s, Event::Notify(n("t1", proto::NotificationKind::Finished)));
    let changes = s.take_changes();
    assert!(changes.withdrawn_notifications.is_empty());
    assert_eq!(changes.notifications.len(), 1);
    assert_eq!(changes.notifications[0].kind, proto::NotificationKind::Finished);
}

#[test]
fn the_local_network_comes_first_and_tailscale_backs_it_up() {
    let mut s = session();
    s.set_server(both_paths(), device());
    let effects = s.take_effects();
    assert_eq!(dialled(&effects), LAN_URL);
    // The LAN attempt fails: Tailscale at once, no backoff.
    s.on_closed(opened(&effects), Some("No route to host".into()));
    let effects = s.take_effects();
    assert_eq!(dialled(&effects), URL);
    assert!(matches!(s.take_changes().connection, Some(Connection::Connecting { .. })));
    // Both fail: back off; the LAN address that failed isn't first again here.
    s.on_closed(opened(&effects), None);
    let effects = s.take_effects();
    assert!(matches!(s.take_changes().connection, Some(Connection::Waiting { .. })));
    let (t, _) = timer(&effects);
    s.on_timer(t);
    assert_eq!(dialled(&s.take_effects()), URL);

    // Off the local network, Tailscale only.
    let mut s = session();
    s.network_changed(false, true);
    s.set_server(both_paths(), device());
    assert_eq!(dialled(&s.take_effects()), URL);
}

#[test]
fn a_silent_or_impostor_lan_falls_back_to_tailscale() {
    // No answer in time.
    let mut s = session();
    s.set_server(both_paths(), device());
    let conn = opened(&s.take_effects());
    s.on_open(conn);
    let (t, _) = timer(&s.take_effects());
    s.on_timer(t);
    assert_eq!(dialled(&s.take_effects()), URL);

    // Something else answers on the LAN (a forged Bonjour answer, say).
    let mut s = session();
    s.set_server(both_paths(), device());
    let conn = opened(&s.take_effects());
    s.on_open(conn);
    s.take_effects();
    let (_, other) = ClientHandshake::start(secure::Auth::Pair, "guess").unwrap();
    let (reply, _) = HostOpening::read(&other).unwrap().accept("guess").unwrap();
    s.on_binary(conn, &reply);
    let effects = s.take_effects();
    assert!(effects.contains(&Effect::Close { conn }));
    assert_eq!(dialled(&effects), URL);
}

#[test]
fn no_usable_path_is_unreachable_until_the_network_changes() {
    let mut s = session();
    s.network_changed(false, false);
    s.set_server(both_paths(), device());
    let effects = s.take_effects();
    assert!(!effects.iter().any(|e| matches!(e, Effect::Open { .. })), "nothing dialled");
    assert_eq!(
        s.take_changes().connection,
        Some(Connection::Unreachable { reason: UNREACHABLE.into() })
    );
    // A message waits meanwhile.
    let (tx, mut held) = futures_channel::oneshot::channel();
    s.call(op_send("a"), Some(tx)).unwrap();
    // Tailscale comes on: it connects, and the message goes once welcomed.
    s.network_changed(false, true);
    let effects = s.take_effects();
    assert_eq!(dialled(&effects), URL);
    let (mut mac, effects) = handshake(&mut s, opened(&effects), TOKEN, welcome(None));
    let sent = mac.read(&effects);
    assert_eq!(sent[0].1["op"], "a");
    mac.reply(&mut s, sent[0].0, Response::Done);
    assert_eq!(held.try_recv().unwrap(), Some(Ok(Response::Done)));
}

#[test]
fn the_lan_turning_up_moves_the_connection_off_tailscale() {
    let mut s = session();
    s.set_server(paths(), device());
    let conn = opened(&s.take_effects());
    let (_mac, _) = handshake(&mut s, conn, TOKEN, welcome(None));
    // A message in flight moves with it.
    let (tx, mut moved) = futures_channel::oneshot::channel();
    s.call(op_send("m"), Some(tx)).unwrap();
    s.take_effects();
    // A forged answer pointing at the internet is ignored...
    s.lan_found("8.8.8.8:7842");
    assert!(s.take_effects().is_empty());
    // ...a private one moves the connection (kept only once the Mac answers there).
    s.lan_found(LAN);
    let effects = s.take_effects();
    assert!(effects.contains(&Effect::Close { conn }));
    assert!(!effects.iter().any(|e| matches!(e, Effect::PathsChanged(_))));
    let lan_conn = opened(&effects);
    assert_eq!(dialled(&effects), LAN_URL);
    let welcome_lan = {
        let Response::Welcome(mut w) = welcome(None) else { unreachable!() };
        w.lan_port = Some(7842);
        Response::Welcome(w)
    };
    let (mut mac, effects) = handshake(&mut s, lan_conn, TOKEN, welcome_lan);
    assert!(effects.contains(&Effect::PathsChanged(both_paths())), "kept after the welcome");
    let sent = mac.read(&effects);
    assert_eq!(sent[0].1["op"], "m");
    mac.reply(&mut s, sent[0].0, Response::Done);
    assert_eq!(moved.try_recv().unwrap(), Some(Ok(Response::Done)));

    // A LAN that fails isn't moved to again until something changes: no ping-pong.
    let lan_welcome = || {
        let Response::Welcome(mut w) = welcome(None) else { unreachable!() };
        w.lan_port = Some(7842);
        Response::Welcome(w)
    };
    let mut s = session();
    s.set_server(paths(), device());
    let conn = opened(&s.take_effects());
    handshake(&mut s, conn, TOKEN, lan_welcome());
    s.lan_found(LAN);
    let lan_conn = opened(&s.take_effects());
    s.on_closed(lan_conn, None);
    let back = s.take_effects();
    assert_eq!(dialled(&back), URL);
    handshake(&mut s, opened(&back), TOKEN, lan_welcome());
    s.lan_found(LAN);
    assert!(!s.take_effects().iter().any(|e| matches!(e, Effect::Open { .. })));
    // Bonjour losing and finding it again (flapping, or forged) moves nothing.
    s.lan_lost();
    s.lan_found(LAN);
    assert!(!s.take_effects().iter().any(|e| matches!(e, Effect::Open { .. })));
    // Nor does another address: one move per network until the LAN works.
    s.lan_found("192.168.1.6:7842");
    assert!(!s.take_effects().iter().any(|e| matches!(e, Effect::Open { .. })));
    // Another network starts afresh.
    s.network_changed(false, true);
    s.network_changed(true, true);
    s.lan_found("192.168.1.6:7842");
    assert_eq!(dialled(&s.take_effects()), "ws://192.168.1.6:7842/v1/ws");
}

#[test]
fn welcomes_keep_the_paths_up_to_date() {
    let mut s = session();
    s.set_server(both_paths(), device());
    let conn = opened(&s.take_effects());
    // The Mac moved its LAN listener, and its Tailscale path is down for
    // now: the Tailscale name is kept, for when it's back and the phone
    // leaves Wi-Fi.
    let Response::Welcome(mut w) = welcome(None) else { unreachable!() };
    w.tailnet = None;
    w.lan_port = Some(9000);
    let (_, effects) = handshake(&mut s, conn, TOKEN, Response::Welcome(w));
    let paths = ServerPaths { lan: Some("192.168.1.5:9000".into()), ..both_paths() };
    assert!(effects.contains(&Effect::PathsChanged(paths)), "{effects:?}");
    // A new Tailscale name replaces it.
    let mut s = session();
    s.set_server(both_paths(), device());
    let conn = opened(&s.take_effects());
    let renamed = "renamed-mac.tail1234.ts.net:47443";
    let Response::Welcome(mut w) = welcome(None) else { unreachable!() };
    w.tailnet = Some(renamed.into());
    let (_, effects) = handshake(&mut s, conn, TOKEN, Response::Welcome(w));
    let paths = ServerPaths { tailnet: Some(renamed.into()), lan: None, ..both_paths() };
    assert!(effects.contains(&Effect::PathsChanged(paths)), "{effects:?}");
}

#[test]
fn a_spent_pairing_code_isnt_tried_on_the_other_path() {
    let mut s = session();
    s.set_server(both_paths(), pairing_code());
    let conn = opened(&s.take_effects());
    Mac::accept(&mut s, conn, CODE);
    s.take_effects();
    s.on_closed(conn, None);
    let effects = s.take_effects();
    assert!(!effects.iter().any(|e| matches!(e, Effect::Open { .. })));
    assert_eq!(
        s.take_changes().connection,
        Some(Connection::Refused { message: PAIRING_INTERRUPTED.into() })
    );
}

#[test]
fn a_message_held_while_unreachable_still_expires() {
    let now = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1_000_000));
    let mut s = session_at(&now);
    s.network_changed(false, false);
    s.set_server(both_paths(), device());
    s.take_effects();
    // Held while unreachable: a check timer starts with it.
    let (tx, mut held) = futures_channel::oneshot::channel();
    s.call(op_send("a"), Some(tx)).unwrap();
    let (t, delay) = timer(&s.take_effects());
    assert_eq!(delay, HOLD_CHECK_MS);
    now.fetch_add(HOLD_MS, std::sync::atomic::Ordering::Relaxed);
    s.on_timer(t);
    assert_eq!(held.try_recv().unwrap(), Some(Err(Error::Expired)));
    // Nothing held: no timer.
    assert!(!s.take_effects().iter().any(|e| matches!(e, Effect::SetTimer { .. })));
}

#[test]
fn a_welcome_is_checked_even_though_its_authenticated() {
    // A Tailscale name that fails the rules isn't kept (nor ever dialled):
    // the one known stays.
    let mut s = session();
    s.set_server(paths(), device());
    let conn = opened(&s.take_effects());
    let Response::Welcome(mut w) = welcome(None) else { unreachable!() };
    w.tailnet = Some("evil.com:80".into());
    let (_, effects) = handshake(&mut s, conn, TOKEN, Response::Welcome(w));
    assert!(!effects.iter().any(|e| matches!(e, Effect::PathsChanged(_))), "{effects:?}");

    // Another Mac id than the paired one: not this Mac, look elsewhere.
    for bad in ["fedcba9876543210", "NOT-AN-ID"] {
        let mut s = session();
        s.set_server(paths(), device());
        let conn = opened(&s.take_effects());
        let Response::Welcome(mut w) = welcome(None) else { unreachable!() };
        w.mac_id = bad.into();
        let (_, effects) = handshake(&mut s, conn, TOKEN, Response::Welcome(w));
        assert!(effects.contains(&Effect::Close { conn }));
        assert!(!effects.iter().any(|e| matches!(e, Effect::PathsChanged(_))));
        let Some(Connection::Waiting { error, .. }) = s.take_changes().connection else { panic!() };
        assert_eq!(error, IMPOSTOR);
    }
}

#[test]
fn a_lan_address_that_failed_isnt_dialled_first_again_on_this_network() {
    let mut s = session();
    s.set_server(both_paths(), device());
    let effects = s.take_effects();
    // The LAN socket gets a short time to open; then Tailscale.
    let (t, delay) = timer(&effects);
    assert_eq!(delay, LAN_CONNECT_MS);
    s.on_timer(t);
    let back = s.take_effects();
    assert_eq!(dialled(&back), URL);
    // Tailscale drops too: the next round skips the LAN address that failed.
    s.on_closed(opened(&back), None);
    let (t, _) = timer(&s.take_effects());
    s.on_timer(t);
    assert_eq!(dialled(&s.take_effects()), URL);
    // Tailscale fails: the failed LAN address is still tried, last.
    s.on_closed(s.conn, None);
    let last = s.take_effects();
    assert_eq!(dialled(&last), LAN_URL);
    s.on_closed(opened(&last), None);
    s.take_effects();
    // Bonjour confirming the Mac at another address on this network: that's tried first.
    s.lan_found("192.168.1.6:7842");
    assert_eq!(dialled(&s.take_effects()), "ws://192.168.1.6:7842/v1/ws");
    // A new network tries the kept address again.
    let mut s = session();
    s.set_server(both_paths(), device());
    let (t, _) = timer(&s.take_effects());
    s.on_timer(t);
    s.take_effects();
    s.network_changed(false, true);
    s.network_changed(true, true);
    s.on_closed(s.conn, None);
    let (t, _) = timer(&s.take_effects());
    s.on_timer(t);
    assert_eq!(dialled(&s.take_effects()), LAN_URL);
}

#[test]
fn a_lan_socket_that_opens_gets_the_full_handshake_time() {
    let mut s = session();
    s.set_server(both_paths(), device());
    let conn = opened(&s.take_effects());
    s.on_open(conn);
    assert_eq!(timer(&s.take_effects()).1, HANDSHAKE_TIMEOUT_MS);
}

#[test]
fn a_failed_lan_that_is_the_only_path_is_still_tried() {
    // The Mac offers the local network only, and an attempt there failed.
    let lan_only = ServerPaths { tailnet: None, ..both_paths() };
    let mut s = session();
    s.set_server(lan_only, device());
    let (t, _) = timer(&s.take_effects());
    s.on_timer(t);
    // Not unreachable: it backs off and tries the same address again.
    let effects = s.take_effects();
    assert!(matches!(s.take_changes().connection, Some(Connection::Waiting { .. })));
    let (t, _) = timer(&effects);
    s.on_timer(t);
    assert_eq!(dialled(&s.take_effects()), LAN_URL);
}

fn notifications_session() -> Session {
    Session::new(Options { mode: proto::Mode::Notifications, ..options() }, ())
}

#[test]
fn notifications_mode_backs_off_to_five_minutes_and_resets_on_wake_signals() {
    let mut s = notifications_session();
    let mut conn = connected(&mut s).conn;
    let mut delays = Vec::new();
    for _ in 0..9 {
        s.on_closed(conn, Some("network down".into()));
        let effects = s.take_effects();
        let (t, delay) = timer(&effects);
        delays.push(delay);
        s.on_timer(t);
        conn = opened(&s.take_effects());
    }
    assert_eq!(delays, [1_000, 2_000, 5_000, 15_000, 30_000, 60_000, 120_000, 300_000, 300_000]);

    // Back off to 300 s, then network_changed resets backoff to the first step.
    s.on_closed(conn, None);
    assert_eq!(timer(&s.take_effects()).1, 300_000);
    s.network_changed(true, true);
    let conn = opened(&s.take_effects());
    s.on_closed(conn, None);
    assert_eq!(timer(&s.take_effects()).1, 1_000);

    // Back off again, then lan_found resets backoff to the first step.
    for _ in 0..8 {
        let t = s.timer;
        s.on_timer(t);
        let conn = opened(&s.take_effects());
        s.on_closed(conn, None);
        s.take_effects();
    }
    s.lan_found("192.168.1.6:7842");
    let lan_conn = opened(&s.take_effects());
    s.on_closed(lan_conn, None);
    let tailnet_conn = opened(&s.take_effects());
    s.on_closed(tailnet_conn, None);
    assert_eq!(timer(&s.take_effects()).1, 1_000);

    // Back off again, then retry_now resets backoff to the first step.
    for _ in 0..8 {
        let t = s.timer;
        s.on_timer(t);
        let conn = opened(&s.take_effects());
        s.on_closed(conn, None);
        let lan_conn = opened(&s.take_effects());
        s.on_closed(lan_conn, None);
        s.take_effects();
    }
    s.retry_now();
    let conn = opened(&s.take_effects());
    s.on_closed(conn, None);
    // retry_now also cleared lan_failed, so the failed LAN falls back to Tailnet.
    let tailnet_conn = opened(&s.take_effects());
    s.on_closed(tailnet_conn, None);
    assert_eq!(timer(&s.take_effects()).1, 1_000);

    // Pause and resume also resets backoff to the first step.
    for _ in 0..8 {
        let t = s.timer;
        s.on_timer(t);
        let conn = opened(&s.take_effects());
        s.on_closed(conn, None);
        let lan_conn = opened(&s.take_effects());
        s.on_closed(lan_conn, None);
        s.take_effects();
    }
    s.pause();
    s.take_effects();
    s.resume();
    let conn = opened(&s.take_effects());
    s.on_closed(conn, None);
    let lan_conn = opened(&s.take_effects());
    s.on_closed(lan_conn, None);
    assert_eq!(timer(&s.take_effects()).1, 1_000);
}

#[test]
fn notifications_offline_one_hour_caps_reconnect_dials() {
    let mut s = notifications_session();
    s.set_server(both_paths(), device());
    let mut elapsed_ms = 0u64;
    let mut lan_dials = 0u32;
    let mut tailnet_dials = 0u32;
    let mut attempts = 0u32;

    // Simulate 1 hour (3,600,000 ms) of the paired computer being asleep/offline.
    loop {
        let effects = s.take_effects();
        for effect in &effects {
            if let Effect::Open { url, .. } = effect {
                if url == LAN_URL {
                    lan_dials += 1;
                } else if url == URL {
                    tailnet_dials += 1;
                }
            }
        }
        match s.connection() {
            Connection::Connecting { .. } => {
                // Socket fails to connect.
                s.on_closed(s.conn, Some("unreachable".into()));
            }
            Connection::Waiting { retry_in_ms, .. } => {
                attempts += 1;
                if elapsed_ms + retry_in_ms > 3_600_000 {
                    break;
                }
                elapsed_ms += retry_in_ms;
                s.on_timer(s.timer);
            }
            other => panic!("unexpected connection state: {other:?}"),
        }
    }

    assert_eq!(attempts, 19, "5-minute backoff caps offline reconnect attempts over 1 hour");
    assert_eq!(tailnet_dials, attempts);
    assert_eq!(lan_dials, attempts, "failed LAN stays as fallback behind Tailnet");
    assert!(
        lan_dials + tailnet_dials <= 40,
        "expected <= 40 total dials in 1 hour, got {}",
        lan_dials + tailnet_dials
    );

    // When LAN is the only path (no Tailnet), notifications mode still retries LAN.
    let lan_only = ServerPaths { tailnet: None, ..both_paths() };
    let mut s = notifications_session();
    s.set_server(lan_only, device());
    let first = s.take_effects();
    assert_eq!(dialled(&first), LAN_URL);
    s.on_closed(opened(&first), Some("unreachable".into()));
    let (t, delay) = timer(&s.take_effects());
    assert_eq!(delay, 1_000);
    s.on_timer(t);
    assert_eq!(dialled(&s.take_effects()), LAN_URL);
}

#[test]
fn a_host_cant_make_the_client_hold_more_than_the_limits() {
    let mut s = session();
    let mut mac = connected(&mut s);
    for i in 0..limits::MAX_THREADS + 10 {
        mac.event(&mut s, Event::Thread(summary(&i.to_string(), ThreadStatus::Idle)));
    }
    assert_eq!(s.threads.len(), limits::MAX_THREADS, "new ones past the count are dropped");
    // One already kept still changes.
    let mut renamed = summary("0", ThreadStatus::Idle);
    renamed.title = Some("renamed".into());
    mac.event(&mut s, Event::Thread(renamed));
    assert_eq!(s.threads["0"].title.as_deref(), Some("renamed"));
    // Too big, or with an over-long id: dropped, the version kept stays.
    let mut huge = summary("1", ThreadStatus::Idle);
    huge.title = Some("x".repeat(limits::MAX_SUMMARY_BYTES));
    mac.event(&mut s, Event::Thread(huge));
    assert_ne!(s.threads["1"].title.as_deref().map(str::len), Some(limits::MAX_SUMMARY_BYTES));
    let long = summary(&"i".repeat(limits::MAX_ID_BYTES + 1), ThreadStatus::Idle);
    mac.event(&mut s, Event::Thread(long));
    assert_eq!(s.threads.len(), limits::MAX_THREADS);
    // Removing frees room, and the bytes are counted back down.
    let before = s.thread_bytes;
    mac.event(&mut s, Event::ThreadRemoved { thread: "2".into() });
    assert!(s.thread_bytes < before);
    mac.event(&mut s, Event::Thread(summary("new", ThreadStatus::Idle)));
    assert!(s.threads.contains_key("new"));
    s.forget();
    assert_eq!(s.thread_bytes, 0);
}

#[test]
fn everything_held_can_be_reported_again() {
    let mut s = session();
    let mut mac = connected(&mut s);
    mac.event(&mut s, Event::Thread(summary("a", ThreadStatus::Idle)));
    mac.event(&mut s, Event::Thread(summary("b", ThreadStatus::Running)));
    s.take_changes();
    assert!(s.take_changes().threads.is_empty(), "taken already");
    s.report_all();
    assert!(s.take_effects().contains(&Effect::Wake));
    let changes = s.take_changes();
    assert!(changes.projects.is_some());
    let mut ids: Vec<_> = changes.threads.iter().map(|t| t.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["a", "b"]);
}

#[test]
fn a_fresh_pairing_reports_its_granted_features_again() {
    // The desktop drops a pairing's changes until its key is saved, then
    // asks for everything again (#588): the features come with it.
    let archive = vec![proto::Feature::ThreadArchive];
    let mut s = Session::new(Options { features: archive.clone(), ..options() }, ());
    s.set_server(paths(), pairing_code());
    s.take_effects();
    let mut mac = Mac::accept(&mut s, 1, CODE);
    let hello = mac.read(&s.take_effects());
    s.confirm_pairing(true);
    let Response::Welcome(w) = welcome(Some("secret")) else { unreachable!() };
    mac.reply(&mut s, hello[0].0, Response::Welcome(Welcome { features: archive.clone(), ..w }));
    let first = s.take_changes();
    assert_eq!(first.granted.as_ref(), Some(&archive));
    assert!(s.take_changes().granted.is_none(), "taken already");
    s.report_all();
    let again = s.take_changes();
    assert_eq!(again.granted, first.granted);
    assert!(again.plugins.is_some());
    assert!(again.connection.is_none(), "the connection didn't change");
}

#[test]
fn a_card_waiting_at_pairing_is_reported_again() {
    // A card the host sends right after the welcome lands in changes the
    // desktop drops while the pairing is saved: report_all says it again.
    let mut s = session();
    s.set_server(paths(), pairing_code());
    s.take_effects();
    let mut mac = Mac::accept(&mut s, 1, CODE);
    let hello = mac.read(&s.take_effects());
    s.confirm_pairing(true);
    mac.reply(&mut s, hello[0].0, welcome(Some("secret")));
    let card = proto::Approval { id: 7, title: "Card".into(), ..Default::default() };
    let note = proto::AppNotification { id: 3, title: "Note".into(), ..Default::default() };
    mac.event(&mut s, Event::Approvals { approvals: vec![card.clone()] });
    mac.event(&mut s, Event::AppNotifications { notifications: vec![note.clone()] });
    let first = s.take_changes();
    assert_eq!(first.approvals, Some(vec![card.clone()]));
    assert_eq!(first.app_notifications, Some(vec![note.clone()]));
    let quiet = s.take_changes();
    assert!(quiet.approvals.is_none() && quiet.app_notifications.is_none(), "taken already");
    s.report_all();
    let again = s.take_changes();
    assert_eq!(again.approvals, Some(vec![card]));
    assert_eq!(again.app_notifications, Some(vec![note]));
}

#[test]
fn held_ops_say_when_they_go_out() {
    use crate::HeldOp;
    let mut s = session();
    let mac = connected(&mut s);
    s.take_changes();
    let conn = reconnect(&mut s, mac.conn);
    let (tx, _waiting) = futures_channel::oneshot::channel();
    s.call(op_send("a"), Some(tx)).unwrap();
    let held = |sent| Some(vec![HeldOp { op: "a".into(), sent }]);
    assert_eq!(s.take_changes().held, held(false));
    // Nothing new: nothing said.
    assert_eq!(s.take_changes().held, None);
    // It goes after the welcome: now it can't be cancelled.
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    let sent = mac.read(&effects);
    assert_eq!(s.take_changes().held, held(true));
    mac.reply(&mut s, sent[0].0, Response::Done);
    assert_eq!(s.take_changes().held, Some(vec![]));
}

#[test]
fn report_all_emits_held_snapshot_both_non_empty_and_empty() {
    use crate::HeldOp;
    let mut s = session();
    let mac = connected(&mut s);
    s.take_changes();
    let _conn = reconnect(&mut s, mac.conn);
    let (tx, _rx) = futures_channel::oneshot::channel();
    s.call(op_send("a"), Some(tx)).unwrap();
    let held_a = Some(vec![HeldOp { op: "a".into(), sent: false }]);
    assert_eq!(s.take_changes().held, held_a);
    assert_eq!(s.take_changes().held, None);

    // Non-empty snapshot forced by report_all, then deltas resume.
    s.report_all();
    assert_eq!(s.take_changes().held, held_a);
    assert_eq!(s.take_changes().held, None);

    // Cancel the last op, then call report_all before taking: must still emit
    // Some([]) so a caller that saw [a] clears it, then resume deltas.
    assert_eq!(s.cancel_held("a"), Ok(()));
    s.report_all();
    assert_eq!(s.take_changes().held, Some(vec![]));
    assert_eq!(s.take_changes().held, None);
}

#[test]
fn a_request_answers_its_failure_through_the_responder() {
    let now = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1_000_000));
    let mut s = session_at(&now);
    let mac = connected(&mut s);
    let conn = reconnect(&mut s, mac.conn);
    // Not a held kind: refused at once, through the responder.
    let (tx, mut models) = futures_channel::oneshot::channel();
    s.request(Request::Models { cwd: None }, tx, None);
    assert_eq!(models.try_recv().unwrap(), Some(Err(Error::NotConnected)));
    // Made a while ago (its images uploaded first): its hold counts from then.
    let (tx, mut old) = futures_channel::oneshot::channel();
    s.request(op_send("old"), tx, Some(1_000_000 - HOLD_MS + 1_000));
    let (tx, mut new) = futures_channel::oneshot::channel();
    s.request(op_send("new"), tx, None);
    now.fetch_add(1_000, std::sync::atomic::Ordering::Relaxed);
    s.on_closed(conn, Some("gone".into()));
    let (t, _) = timer(&s.take_effects());
    s.on_timer(t);
    assert_eq!(old.try_recv().unwrap(), Some(Err(Error::Expired)));
    assert_eq!(new.try_recv().unwrap(), None);
}

// ---- The new-thread gate (`exact_new_threads`) ---------------------------------

fn gated() -> Session {
    let mut s = session();
    s.exact_new_threads();
    s
}

fn listing(paths: &[&str]) -> Event {
    Event::Projects {
        projects: paths
            .iter()
            .map(|path| Project {
                path: (*path).into(),
                name: "app".into(),
                icon: None,
                threads: Vec::new(),
                git: None,
                projectless: false,
                orchestrate: None,
            })
            .collect(),
    }
}

fn new_thread(cwd: &str, op: &str) -> Request {
    Request::NewThread(proto::NewThread {
        cwd: cwd.into(),
        prompt: "hi".into(),
        op: Some(op.into()),
        ..proto::NewThread::default()
    })
}

fn upload() -> Request {
    Request::Upload {
        name: "a.png".into(),
        media_type: "image/png".into(),
        data_base64: "AA==".into(),
    }
}

/// Offline, and through the replay at the next Welcome, a new thread waits
/// for that connection's project list; it goes once the list has its
/// project, exactly.
#[test]
fn a_new_thread_waits_for_this_connections_project_list() {
    let mut s = gated();
    let mac = connected(&mut s);
    let conn = reconnect(&mut s, mac.conn);
    let (tx, mut done) = futures_channel::oneshot::channel();
    s.call(new_thread("/Users/me/app", "op-1"), Some(tx)).unwrap();
    // Welcomed: the replay holds it until the list comes.
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    assert!(mac.read(&effects).is_empty(), "nothing before the project list");
    assert_eq!(s.offers_project("/Users/me/app"), None);
    // A list with only its parent folder isn't enough...
    mac.event(&mut s, listing(&["/Users/me"]));
    assert_eq!(done.try_recv().unwrap(), Some(Err(Error::ProjectGone)));
    // ...and one made now, with the right list, goes at once.
    mac.event(&mut s, listing(&["/Users/me/app"]));
    s.take_effects();
    let (tx, mut done) = futures_channel::oneshot::channel();
    s.call(new_thread("/Users/me/app", "op-2"), Some(tx)).unwrap();
    let sent = mac.read(&s.take_effects());
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1["op"], "op-2");
    mac.reply(&mut s, sent[0].0, Response::ThreadStarted { thread: "t1".into() });
    assert!(matches!(done.try_recv().unwrap(), Some(Ok(Response::ThreadStarted { .. }))));
}

/// A chat with no project (#576) names no folder: it goes once the list
/// has the "No project" group, and is refused by a list without it (an
/// older computer, or one that didn't grant the feature).
#[test]
fn a_chat_with_no_project_needs_the_no_project_group() {
    let projectless = |op: &str| {
        Request::NewThread(proto::NewThread {
            prompt: "hi".into(),
            projectless: true,
            op: Some(op.into()),
            ..proto::NewThread::default()
        })
    };
    let mut s = gated();
    let mut mac = connected(&mut s);
    mac.event(&mut s, listing(&["/Users/me/app"]));
    s.take_effects();
    let (tx, mut done) = futures_channel::oneshot::channel();
    s.call(projectless("op-1"), Some(tx)).unwrap();
    assert_eq!(done.try_recv().unwrap(), Some(Err(Error::ProjectGone)));
    mac.event(&mut s, listing(&["/Users/me/app", proto::PROJECTLESS_KEY]));
    s.take_effects();
    let (tx, _done) = futures_channel::oneshot::channel();
    s.call(projectless("op-2"), Some(tx)).unwrap();
    let sent = mac.read(&s.take_effects());
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1["projectless"], true);
}

/// Made while connected but before this connection's list came: held, then
/// sent when the list has it. Other requests aren't held back.
#[test]
fn a_new_thread_made_before_the_list_goes_when_it_comes() {
    let mut s = gated();
    let mut mac = connected(&mut s);
    let (tx, mut done) = futures_channel::oneshot::channel();
    s.call(new_thread("/Users/me/app", "op-1"), Some(tx)).unwrap();
    let (tx, _m) = futures_channel::oneshot::channel();
    s.call(op_send("m"), Some(tx)).unwrap();
    let sent = mac.read(&s.take_effects());
    assert_eq!(sent.iter().map(|(_, r)| r["op"].clone()).collect::<Vec<_>>(), ["m"]);
    mac.event(&mut s, listing(&["/Users/me/app"]));
    let sent = mac.read(&s.take_effects());
    assert_eq!(sent.iter().map(|(_, r)| r["op"].clone()).collect::<Vec<_>>(), ["op-1"]);
    assert_eq!(done.try_recv().unwrap(), None);
}

/// One that went out on an earlier connection, then finds the project gone
/// from the next one's list, may have run: it stays unconfirmed with its op
/// and isn't sent again.
#[test]
fn a_new_thread_that_went_out_before_becomes_unconfirmed_not_resent() {
    let mut s = gated();
    let mut mac = connected(&mut s);
    mac.event(&mut s, listing(&["/Users/me/app"]));
    s.take_effects();
    let (tx, mut done) = futures_channel::oneshot::channel();
    s.call(new_thread("/Users/me/app", "op-1"), Some(tx)).unwrap();
    assert_eq!(mac.read(&s.take_effects()).len(), 1);
    // The connection drops after the hand-off, before an answer.
    let conn = reconnect(&mut s, mac.conn);
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    assert!(mac.read(&effects).is_empty(), "not replayed before the list");
    mac.event(&mut s, listing(&["/Users/me/other"]));
    assert!(mac.read(&s.take_effects()).is_empty());
    assert_eq!(done.try_recv().unwrap(), Some(Err(Error::Unconfirmed)));
    // And had the project still been there, it would go again with its op.
    let mut s = gated();
    let mut mac = connected(&mut s);
    mac.event(&mut s, listing(&["/Users/me/app"]));
    s.take_effects();
    let (tx, _done) = futures_channel::oneshot::channel();
    s.call(new_thread("/Users/me/app", "op-1"), Some(tx)).unwrap();
    s.take_effects();
    let conn = reconnect(&mut s, mac.conn);
    let (mut mac, _) = handshake(&mut s, conn, TOKEN, welcome(None));
    mac.event(&mut s, listing(&["/Users/me/app"]));
    let again = mac.read(&s.take_effects());
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].1["op"], "op-1");
}

/// A draft's image is checked against this connection's list right before
/// its `Upload` goes: a list that dropped the project in between sends no
/// bytes. An existing thread's uploads aren't checked; a phone's session
/// (without `exact_new_threads`) sends new threads as before.
#[test]
fn a_draft_upload_goes_only_while_the_list_has_its_project() {
    let mut s = gated();
    let mut mac = connected(&mut s);
    // Before the list: not sent, goes again once connected.
    let (tx, mut early) = futures_channel::oneshot::channel();
    s.upload_for_new_thread(upload(), tx, "/Users/me/app");
    assert_eq!(early.try_recv().unwrap(), Some(Err(Error::NotConnected)));
    mac.event(&mut s, listing(&["/Users/me/app"]));
    s.take_effects();
    let (tx, _ok) = futures_channel::oneshot::channel();
    s.upload_for_new_thread(upload(), tx, "/Users/me/app");
    assert_eq!(mac.read(&s.take_effects()).len(), 1);
    // The app thread released the next image; the list changes first.
    mac.event(&mut s, listing(&["/Users/me/other"]));
    s.take_effects();
    let (tx, mut gone) = futures_channel::oneshot::channel();
    s.upload_for_new_thread(upload(), tx, "/Users/me/app");
    assert!(frames(&s.take_effects()).is_empty(), "zero Upload frames");
    assert_eq!(gone.try_recv().unwrap(), Some(Err(Error::ProjectGone)));
    // An existing thread's upload goes as ever.
    let (tx, _existing) = futures_channel::oneshot::channel();
    s.request(upload(), tx, None);
    assert_eq!(mac.read(&s.take_effects()).len(), 1);

    let mut phone = session();
    let mut mac = connected(&mut phone);
    let (tx, _done) = futures_channel::oneshot::channel();
    phone.call(new_thread("/Users/me/app/sub", "op-p"), Some(tx)).unwrap();
    assert_eq!(mac.read(&phone.take_effects()).len(), 1, "a phone isn't gated");
}

/// Connected, a project list that's slow to come doesn't stretch the hold:
/// a hold check runs while new threads wait for it, and one past
/// [`HOLD_MS`] never goes, even when the list arrives with its project
/// (the host may have forgotten its op by then, and would run it again).
#[test]
fn a_delayed_project_list_doesnt_outlast_the_hold() {
    let now = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1_000_000));
    let mut s = session_at(&now);
    s.exact_new_threads();
    let mut mac = connected(&mut s);
    mac.event(&mut s, listing(&["/Users/me/app"]));
    s.take_effects();
    // One goes out, and the connection drops before its answer.
    let (tx, mut sent) = futures_channel::oneshot::channel();
    s.call(new_thread("/Users/me/app", "op-sent"), Some(tx)).unwrap();
    assert_eq!(mac.read(&s.take_effects()).len(), 1);
    let conn = reconnect(&mut s, mac.conn);
    // One made offline never went.
    let (tx, mut unsent) = futures_channel::oneshot::channel();
    s.call(new_thread("/Users/me/app", "op-unsent"), Some(tx)).unwrap();
    // Welcomed, but the list is slow: both wait, and a hold check runs.
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    assert!(mac.read(&effects).is_empty());
    let (t, delay) = timer(&effects);
    assert!(delay <= 30_000, "checked while connected: {delay} ms");
    now.fetch_add(HOLD_MS, std::sync::atomic::Ordering::Relaxed);
    s.on_timer(t);
    assert_eq!(sent.try_recv().unwrap(), Some(Err(Error::Unconfirmed)));
    assert_eq!(unsent.try_recv().unwrap(), Some(Err(Error::Expired)));
    // The list comes at last: nothing is replayed.
    mac.event(&mut s, listing(&["/Users/me/app"]));
    assert!(mac.read(&s.take_effects()).is_empty(), "nothing goes past the hold");
}

/// Expired at admission too: if the hold check hasn't fired yet when the
/// list comes, the age is checked before anything goes.
#[test]
fn a_held_new_thread_past_the_hold_isnt_admitted_when_the_list_comes() {
    let now = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1_000_000));
    let mut s = session_at(&now);
    s.exact_new_threads();
    let mut mac = connected(&mut s);
    mac.event(&mut s, listing(&["/Users/me/app"]));
    s.take_effects();
    let (tx, mut sent) = futures_channel::oneshot::channel();
    s.call(new_thread("/Users/me/app", "op-sent"), Some(tx)).unwrap();
    s.take_effects();
    let conn = reconnect(&mut s, mac.conn);
    let (tx, mut unsent) = futures_channel::oneshot::channel();
    s.call(new_thread("/Users/me/app", "op-unsent"), Some(tx)).unwrap();
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    assert!(mac.read(&effects).is_empty());
    // No timer fires; the list comes past the limit.
    now.fetch_add(HOLD_MS, std::sync::atomic::Ordering::Relaxed);
    mac.event(&mut s, listing(&["/Users/me/app"]));
    assert!(mac.read(&s.take_effects()).is_empty());
    assert_eq!(sent.try_recv().unwrap(), Some(Err(Error::Unconfirmed)));
    assert_eq!(unsent.try_recv().unwrap(), Some(Err(Error::Expired)));
}

/// Changes say whether the project list is this connection's, so a drop
/// and a reconnect taken together don't pass the last one's off as new.
#[test]
fn changes_say_whether_the_list_is_this_connections() {
    let mut s = session();
    let mut mac = connected(&mut s);
    mac.event(&mut s, listing(&["/Users/me/app"]));
    assert_eq!(s.take_changes().synced, Some(true));
    // Dropped and welcomed again before anyone took the changes.
    let conn = reconnect(&mut s, mac.conn);
    let (mut mac, _) = handshake(&mut s, conn, TOKEN, welcome(None));
    let changes = s.take_changes();
    assert!(matches!(changes.connection, Some(Connection::Connected { .. })));
    assert_eq!(changes.synced, Some(false), "the old list isn't this connection's");
    mac.event(&mut s, listing(&["/Users/me/app"]));
    assert_eq!(s.take_changes().synced, Some(true));
}

#[test]
fn the_archive_is_the_hosts_to_list_and_its_changes_only_a_signal() {
    let mut s =
        Session::new(Options { features: vec![proto::Feature::ThreadArchive], ..options() }, ());
    assert!(!s.supports_archive(), "not before a welcome");
    s.set_server(paths(), device());
    let conn = opened(&s.take_effects());
    let granted = match welcome(None) {
        Response::Welcome(w) => {
            Response::Welcome(Welcome { features: vec![proto::Feature::ThreadArchive], ..w })
        }
        _ => unreachable!(),
    };
    let (mut mac, _) = handshake(&mut s, conn, TOKEN, granted);
    s.take_changes();
    assert!(s.supports_archive());

    mac.event(&mut s, Event::Thread(summary("live", ThreadStatus::Idle)));
    mac.event(&mut s, Event::ArchivedChanged);
    let changes = s.take_changes();
    assert!(changes.archive_changed);
    // Archived threads are never kept with the live ones.
    assert_eq!(changes.threads.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["live"]);
    assert_eq!(s.counts().1, 1);
    assert!(!s.take_changes().archive_changed, "said once");

    // An older host grants nothing: the archive's calls aren't offered.
    let mut old =
        Session::new(Options { features: vec![proto::Feature::ThreadArchive], ..options() }, ());
    connected(&mut old);
    assert!(!old.supports_archive());
}

#[test]
fn a_request_its_caller_stopped_waiting_for_is_forgotten_before_the_next() {
    let mut s = session();
    let mut mac = connected(&mut s);
    s.take_effects();
    let read = |start| Request::FileLines { view: 1, file: 3, start, count: 500 };
    // Three reads out, none answered; the caller drops two of them.
    let (tx, first) = futures_channel::oneshot::channel();
    s.request(read(0), tx, None);
    let (tx, mut kept) = futures_channel::oneshot::channel();
    s.request(read(500), tx, None);
    let (tx, third) = futures_channel::oneshot::channel();
    s.request(read(1_000), tx, None);
    let sent = mac.read(&s.take_effects());
    assert_eq!((sent.len(), s.pending_len()), (3, 3));
    drop((first, third));
    // The next request forgets them: only the waited-for ones are pending.
    let (tx, _next) = futures_channel::oneshot::channel();
    s.request(read(1_500), tx, None);
    assert_eq!(s.pending_len(), 2);
    // A late reply to a forgotten one goes nowhere; the kept one is answered.
    let lines = |start| Response::FileLines {
        start,
        lines: Vec::new(),
        total: 0,
        done: true,
        language: None,
    };
    mac.reply(&mut s, sent[0].0, lines(0));
    mac.reply(&mut s, sent[1].0, lines(500));
    assert!(matches!(kept.try_recv(), Ok(Some(Ok(Response::FileLines { start: 500, .. })))));
    assert_eq!(s.pending_len(), 1);
}

/// A device that asks for [`Feature::ThreadsListed`].
fn listing_session() -> Session {
    Session::new(Options { features: vec![Feature::ThreadsListed], ..options() }, ())
}

/// A welcome that grants `features`.
fn welcome_with(features: &[Feature]) -> Response {
    let Response::Welcome(welcome) = welcome(None) else { unreachable!() };
    Response::Welcome(Welcome { features: features.to_vec(), ..welcome })
}

/// Connect a paired device to a host granting `features`.
fn connected_with(s: &mut Session, features: &[Feature]) -> Mac {
    s.set_server(paths(), device());
    let conn = opened(&s.take_effects());
    let (mac, _) = handshake(s, conn, TOKEN, welcome_with(features));
    mac
}

/// Drop `mac`'s connection and connect again to a host granting `features`.
fn reconnected_with(s: &mut Session, mac: &Mac, features: &[Feature]) -> Mac {
    let conn = reconnect(s, mac.conn);
    let (mac, _) = handshake(s, conn, TOKEN, welcome_with(features));
    mac
}

fn ids(changes: &Changes) -> Vec<&str> {
    let mut ids: Vec<&str> = changes.threads.iter().map(|t| t.id.as_str()).collect();
    ids.sort_unstable();
    ids
}

#[test]
fn threads_gone_while_away_go_at_the_end_of_the_new_list() {
    let mut s = listing_session();
    let mut mac = connected_with(&mut s, &[Feature::ThreadsListed]);
    assert!(s.granted(Feature::ThreadsListed));
    // "a" is archived, "b" deleted and "c" finishes while the device is away;
    // "p" is a parent whose subthreads were "a" and "b".
    let child =
        |id: &str| ThreadSummary { parent: Some("p".into()), ..summary(id, ThreadStatus::Running) };
    for thread in [
        child("a"),
        child("b"),
        summary("c", ThreadStatus::Running),
        summary("p", ThreadStatus::Idle),
    ] {
        mac.event(&mut s, Event::Thread(thread));
    }
    mac.event(&mut s, Event::ThreadsListed);
    let changes = s.take_changes();
    assert_eq!(ids(&changes), ["a", "b", "c", "p"]);
    assert!(changes.removed_threads.is_empty(), "nothing held before: nothing goes");

    let mut mac = reconnected_with(&mut s, &mac, &[Feature::ThreadsListed]);
    mac.event(&mut s, Event::Thread(summary("c", ThreadStatus::Idle)));
    mac.event(&mut s, Event::Thread(summary("p", ThreadStatus::Idle)));
    let changes = s.take_changes();
    assert!(changes.removed_threads.is_empty(), "the list doesn't empty before its end");
    assert_eq!(ids(&changes), ["c"], "unchanged 'p' is not re-emitted on reconnect");

    mac.event(&mut s, Event::ThreadsListed);
    let changes = s.take_changes();
    assert_eq!(changes.removed_threads, ["a", "b"], "the parent counts no subthreads now");
    assert!(changes.threads.is_empty());

    // A second marker on the same connection changes nothing.
    mac.event(&mut s, Event::ThreadsListed);
    assert!(s.take_changes().removed_threads.is_empty());
}

#[test]
fn an_older_host_without_the_marker_keeps_what_was_held() {
    let mut s = listing_session();
    let mut mac = connected_with(&mut s, &[]);
    assert!(!s.granted(Feature::ThreadsListed));
    mac.event(&mut s, Event::Thread(summary("a", ThreadStatus::Running)));
    mac.event(&mut s, Event::Thread(summary("b", ThreadStatus::Running)));
    s.take_changes();

    let mut mac = reconnected_with(&mut s, &mac, &[]);
    mac.event(&mut s, Event::Thread(summary("b", ThreadStatus::Idle)));
    // Not granted: one that comes anyway means nothing.
    mac.event(&mut s, Event::ThreadsListed);
    let changes = s.take_changes();
    assert!(changes.removed_threads.is_empty(), "as before: only ThreadRemoved drops one");
    assert_eq!(ids(&changes), ["b"]);
}

#[test]
fn a_list_cut_off_by_a_dropped_connection_removes_nothing() {
    let mut s = listing_session();
    let mut mac = connected_with(&mut s, &[Feature::ThreadsListed]);
    for id in ["a", "b", "c"] {
        mac.event(&mut s, Event::Thread(summary(id, ThreadStatus::Running)));
    }
    mac.event(&mut s, Event::ThreadsListed);
    s.take_changes();

    // The connection drops after "a", before the rest and the marker.
    let mut mac = reconnected_with(&mut s, &mac, &[Feature::ThreadsListed]);
    mac.event(&mut s, Event::Thread(summary("a", ThreadStatus::Idle)));
    let mut mac = reconnected_with(&mut s, &mac, &[Feature::ThreadsListed]);
    assert!(s.take_changes().removed_threads.is_empty());

    // The next connection's list counts on its own: "a" isn't kept by the
    // cut-off one, and "c" went in between.
    mac.event(&mut s, Event::Thread(summary("b", ThreadStatus::Idle)));
    mac.event(&mut s, Event::ThreadsListed);
    let mut removed = s.take_changes().removed_threads;
    removed.sort();
    assert_eq!(removed, ["a", "c"]);
}

#[test]
fn multi_chunk_item_detail_wakes_only_on_completion() {
    let mut s = Session::new(
        Options { features: vec![Feature::RichItems, Feature::ItemDetail], ..options() },
        (),
    );
    let mut mac = connected_with(&mut s, &[Feature::RichItems, Feature::ItemDetail]);
    s.open_thread("t1".into());
    let reqs = mac.read(&s.take_effects());
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].1["request"], "open_thread");
    let open_id = reqs[0].0;

    let item = Item {
        ix: 0,
        id: 0,
        at: None,
        kind: ItemKind::Tool(proto::Tool {
            name: "bash".into(),
            summary: "run".into(),
            input: String::new(),
            output: None,
            permission: None,
            questions: vec![],
            answers: vec![],
            images: vec![],
            image_captions: vec![],
            documents: vec![],
        }),
        meta: Some(Box::new(proto::ItemMeta { rev: 1, ..proto::ItemMeta::default() })),
    };
    mac.reply(
        &mut s,
        open_id,
        Response::Transcript(proto::Transcript {
            thread: "t1".into(),
            items: vec![item],
            earlier: 0,
        }),
    );
    let _ = s.take_changes();
    let _ = s.take_effects();

    // Start a 32-chunk (8 MiB) detail fetch.
    s.request_detail("t1", 0, proto::DetailPart::ToolOutput);
    let _ = s.take_changes();
    let reqs = mac.read(&s.take_effects());
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].1["request"], "item_detail");
    assert_eq!(reqs[0].1["offset"], 0);
    let mut req_id = reqs[0].0;

    let chunks = 32usize;
    let chunk_size = proto::DETAIL_CHUNK;
    let total = (chunks * chunk_size) as u64;
    let chunk_text = "x".repeat(chunk_size);
    let mut intermediate_wakes = 0usize;

    for i in 0..chunks {
        let offset = (i * chunk_size) as u64;
        mac.reply(
            &mut s,
            req_id,
            Response::ItemDetail(proto::DetailChunk {
                item: 0,
                rev: 1,
                part: proto::DetailPart::ToolOutput,
                offset,
                total,
                truncated: false,
                text: chunk_text.clone(),
            }),
        );
        let effects = s.take_effects();
        if i + 1 < chunks {
            if effects.contains(&Effect::Wake) {
                intermediate_wakes += 1;
            }
            let next_reqs = mac.read(&effects);
            assert_eq!(next_reqs.len(), 1);
            assert_eq!(next_reqs[0].1["request"], "item_detail");
            assert_eq!(next_reqs[0].1["offset"], (i + 1) * chunk_size);
            req_id = next_reqs[0].0;
        } else {
            assert!(
                effects.contains(&Effect::Wake),
                "final chunk must wake the app once detail is ready"
            );
        }
    }

    assert_eq!(intermediate_wakes, 0, "intermediate detail chunks must not wake the app");
    let changes = s.take_changes();
    assert_eq!(changes.details.len(), 1);
    match &changes.details[0].state {
        crate::DetailState::Ready { text, truncated } => {
            assert_eq!(text.len(), chunks * chunk_size);
            assert!(!truncated);
        }
        other => panic!("expected Ready detail, got {other:?}"),
    }
}

#[test]
fn reconnect_deduplicates_unchanged_threads_and_projects() {
    let mut s = listing_session();
    let mut mac = connected_with(&mut s, &[Feature::ThreadsListed]);
    let projects: Vec<proto::Project> = (0..10)
        .map(|i| proto::Project {
            path: format!("/work/proj-{i}"),
            name: format!("proj-{i}"),
            icon: None,
            threads: Vec::new(),
            git: Some(false),
            projectless: false,
            orchestrate: None,
        })
        .collect();
    let threads: Vec<ThreadSummary> =
        (0..50).map(|i| summary(&format!("t-{i}"), ThreadStatus::Idle)).collect();

    // Initial connect: all 10 projects and 50 threads are dirty.
    mac.event(&mut s, Event::Projects { projects: projects.clone() });
    for t in &threads {
        mac.event(&mut s, Event::Thread(t.clone()));
    }
    mac.event(&mut s, Event::ThreadsListed);
    let initial = s.take_changes();
    assert_eq!(initial.projects.as_ref().map(Vec::len), Some(10));
    assert_eq!(initial.threads.len(), 50);

    // Reconnect with identical projects and threads: 0 dirty projects, 0 dirty threads.
    let mut mac = reconnected_with(&mut s, &mac, &[Feature::ThreadsListed]);
    mac.event(&mut s, Event::Projects { projects: projects.clone() });
    for t in &threads {
        mac.event(&mut s, Event::Thread(t.clone()));
    }
    mac.event(&mut s, Event::ThreadsListed);
    let reconnected = s.take_changes();
    assert!(reconnected.projects.is_none(), "unchanged projects must not be marked dirty");
    assert!(reconnected.threads.is_empty(), "unchanged threads must not be marked dirty");
    assert!(reconnected.removed_threads.is_empty());

    // Reorder projects, update one thread, and omit one removed thread: only diffs emit.
    let mut reordered = projects;
    reordered.swap(0, 1);
    let mut mac = reconnected_with(&mut s, &mac, &[Feature::ThreadsListed]);
    mac.event(&mut s, Event::Projects { projects: reordered });
    for (i, t) in threads.iter().enumerate() {
        if i == 49 {
            continue;
        }
        let mut t = t.clone();
        if i == 0 {
            t.status = ThreadStatus::Running;
        }
        mac.event(&mut s, Event::Thread(t));
    }
    mac.event(&mut s, Event::ThreadsListed);
    let diff = s.take_changes();
    assert_eq!(diff.projects.as_ref().map(Vec::len), Some(10), "reordered projects emit");
    assert_eq!(ids(&diff), ["t-0"], "only the changed thread emits");
    assert_eq!(diff.removed_threads, ["t-49"], "removed thread is still dropped");
}

#[test]
fn reconnect_open_thread_diffs_forward_shifted_window_without_reset() {
    let mut s = session();
    let mut mac = connected(&mut s);
    let item = |i: u64, text: &str| proto::Item {
        id: i + 1,
        ix: i,
        at: None,
        kind: proto::ItemKind::Notice {
            text: text.into(),
            error: false,
            divider: false,
            folder_gone: None,
        },
        meta: None,
    };

    // Open a thread whose history has 100 items: host returns the last 60 (earlier = 40).
    s.open_thread("t1".into());
    let reqs = mac.read(&s.take_effects());
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].1["request"], "open_thread");
    let initial: Vec<proto::Item> = (40..100u64).map(|i| item(i, &format!("m-{i}"))).collect();
    mac.reply(
        &mut s,
        reqs[0].0,
        Response::Transcript(proto::Transcript {
            thread: "t1".into(),
            items: initial,
            earlier: 40,
        }),
    );
    let first = s.take_changes();
    assert_eq!(first.transcripts.len(), 1);
    assert!(first.transcripts[0].reset);
    assert_eq!(first.transcripts[0].earlier, 40);
    assert_eq!(first.transcripts[0].items.len(), 60);

    // Reconnect after a turn ran while backgrounded: item 99 updated + 4 new items (100..104).
    // Session reopens asking for the last 60, so host returns 44..104 (earlier = 44, shifted by 4).
    let conn = reconnect(&mut s, mac.conn);
    let (mut mac, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    let reopen = mac.read(&effects);
    assert_eq!(reopen.len(), 1);
    assert_eq!(reopen[0].1["request"], "open_thread");
    let mut shifted: Vec<proto::Item> = (44..104u64).map(|i| item(i, &format!("m-{i}"))).collect();
    shifted[99 - 44] = item(99, "m-99-done");
    mac.reply(
        &mut s,
        reopen[0].0,
        Response::Transcript(proto::Transcript {
            thread: "t1".into(),
            items: shifted,
            earlier: 44,
        }),
    );
    let changes = s.take_changes();
    assert_eq!(changes.transcripts.len(), 1);
    let patch = &changes.transcripts[0];
    assert!(!patch.reset, "forward-shifted reconnect window must not reset");
    assert_eq!(patch.earlier, 40);
    assert_eq!(patch.len, 104);
    let patched_ixs: Vec<u64> = patch.items.iter().map(|i| i.ix).collect();
    assert_eq!(patched_ixs, vec![99, 100, 101, 102, 103]);
}

/// A new thread with a role goes only to a host that granted roles: after
/// a reconnect to an older one, one never sent fails with the reason (it
/// never starts without its role), and one that went is unconfirmed.
#[test]
fn a_role_never_goes_to_a_host_without_roles() {
    let mut s = Session::new(Options { features: vec![Feature::Roles], ..options() }, ());
    let mut mac = connected_with(&mut s, &[Feature::Roles]);
    mac.event(&mut s, orchestrating(&["/work/app"], Some(false)));
    s.take_effects();
    let new = |op: &str| {
        Request::NewThread(proto::NewThread {
            cwd: "/work/app".into(),
            prompt: "Plan it".into(),
            op: Some(op.into()),
            role: Some("coordinator".into()),
            ..Default::default()
        })
    };
    let (tx, mut sent) = futures_channel::oneshot::channel();
    s.call(new("a"), Some(tx)).unwrap();
    assert_eq!(mac.read(&s.take_effects())[0].1["role"], "coordinator");
    let conn = reconnect(&mut s, mac.conn);
    let (tx, mut held) = futures_channel::oneshot::channel();
    s.call(new("b"), Some(tx)).unwrap();
    let (mut old, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    assert!(old.read(&effects).is_empty(), "nothing goes to the older host");
    assert_eq!(sent.try_recv().unwrap(), Some(Err(Error::Unconfirmed)));
    let Some(Err(Error::NotGranted { reason })) = held.try_recv().unwrap() else {
        panic!("refused")
    };
    assert!(reason.contains("Update the app"), "{reason}");
}

/// [`listing`], each project saying `orchestrate`.
fn orchestrating(paths: &[&str], orchestrate: Option<bool>) -> Event {
    let Event::Projects { mut projects } = listing(paths) else { unreachable!() };
    for project in &mut projects {
        project.orchestrate = orchestrate;
    }
    Event::Projects { projects }
}

/// Whether the host gives roles is the whole computer's: a waiting start
/// as the coordinator whose project went from the list meanwhile stops all
/// the same with the plugin off, with the "No project" group listed or
/// nothing at all. With it on, the start goes and the host answers it.
#[test]
fn a_role_waits_for_no_project_that_went() {
    let after = |list: Event| {
        let mut s = Session::new(Options { features: vec![Feature::Roles], ..options() }, ());
        let mut mac = connected_with(&mut s, &[Feature::Roles]);
        mac.event(&mut s, orchestrating(&["/work/app"], Some(true)));
        let conn = reconnect(&mut s, mac.conn);
        let (tx, mut held) = futures_channel::oneshot::channel();
        let mut start = new_thread("/work/app", "a");
        let Request::NewThread(new) = &mut start else { unreachable!() };
        new.role = Some("coordinator".into());
        s.call(start, Some(tx)).unwrap();
        let (mut mac, _) = handshake(&mut s, conn, TOKEN, welcome_with(&[Feature::Roles]));
        mac.event(&mut s, list);
        (mac.read(&s.take_effects()).len(), held.try_recv().unwrap())
    };
    let off = Some(Err(Error::NotGranted { reason: proto::ROLES_OFF.into() }));
    assert_eq!(after(orchestrating(&[], None)), (0, off.clone()));
    assert_eq!(after(orchestrating(&[proto::PROJECTLESS_KEY], None)), (0, off));
    assert_eq!(after(orchestrating(&[proto::PROJECTLESS_KEY], Some(false))), (1, None));
}

#[test]
fn selected_messages_never_downgrade_to_plain_text_after_reconnect() {
    let mut s = Session::new(Options { features: vec![Feature::Mentions], ..options() }, ());
    let mut mac = connected_with(&mut s, &[Feature::Mentions]);
    let mentions =
        vec![proto::Mention { start: 0, end: 2, target: proto::MentionTarget::Thread("a".into()) }];
    let (tx, mut sent) = futures_channel::oneshot::channel();
    s.call(
        Request::Send {
            thread: "t".into(),
            text: "@A".into(),
            images: vec![],
            queue: false,
            op: Some("s".into()),
            mentions: mentions.clone(),
        },
        Some(tx),
    )
    .unwrap();
    assert_eq!(mac.read(&s.take_effects())[0].1["mentions"][0]["target"]["thread"], "a");
    let conn = reconnect(&mut s, mac.conn);
    let (tx, mut held) = futures_channel::oneshot::channel();
    s.call(
        Request::NewThread(proto::NewThread {
            prompt: "@A".into(),
            op: Some("n".into()),
            mentions,
            ..Default::default()
        }),
        Some(tx),
    )
    .unwrap();
    let (mut old, effects) = handshake(&mut s, conn, TOKEN, welcome(None));
    assert!(old.read(&effects).is_empty());
    assert_eq!(sent.try_recv().unwrap(), Some(Err(Error::Unconfirmed)));
    assert!(matches!(held.try_recv().unwrap(), Some(Err(Error::NotGranted { .. }))));
}
