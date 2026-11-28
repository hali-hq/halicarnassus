//! [`HalClient`] with a fake platform: effects come out in order, outside
//! the lock, and async requests resolve with their replies.

use std::sync::Mutex;

use hal_remote_proto::secure::{Channel, HostOpening};
use hal_remote_proto::{ClientMessage, ReplyResult, Response, ServerMessage};

use super::*;

/// What the fake platform was asked to do.
#[derive(Debug, PartialEq)]
enum Call {
    Open(u64, String),
    Send(u64, Vec<u8>),
    Close(u64),
    Timer(u64, u64),
    Paired(MacPaths, String, Arc<Secret>, String),
    Paths(MacPaths),
    Wake,
}

#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<Call>>,
}

impl Fake {
    fn take(&self) -> Vec<Call> {
        std::mem::take(&mut self.calls.lock().unwrap())
    }

    fn push(&self, call: Call) {
        self.calls.lock().unwrap().push(call);
    }
}

impl Platform for Fake {
    fn open_socket(&self, conn: u64, url: String) {
        self.push(Call::Open(conn, url));
    }
    fn send_frame(&self, conn: u64, frame: Vec<u8>) {
        self.push(Call::Send(conn, frame));
    }
    fn close_socket(&self, conn: u64) {
        self.push(Call::Close(conn));
    }
    fn set_timer(&self, timer: u64, delay_ms: u64) {
        self.push(Call::Timer(timer, delay_ms));
    }
    fn paired(&self, paths: MacPaths, device_id: String, token: Arc<Secret>, host_name: String) {
        self.push(Call::Paired(paths, device_id, token, host_name));
    }
    fn paths_changed(&self, paths: MacPaths) {
        self.push(Call::Paths(paths));
    }
    fn wake(&self) {
        self.push(Call::Wake);
    }
}

fn sent(calls: &[Call]) -> Vec<&[u8]> {
    calls
        .iter()
        .filter_map(|c| match c {
            Call::Send(1, frame) => Some(frame.as_slice()),
            _ => None,
        })
        .collect()
}

/// The Mac's side: unseal what the app sent, seal what it says back.
struct Mac(Channel);

impl Mac {
    fn last(&mut self, calls: &[Call]) -> ClientMessage {
        sent(calls)
            .into_iter()
            .filter_map(|frame| self.0.open_json::<ClientMessage>(frame).unwrap())
            .last()
            .expect("a request")
    }

    fn reply(&mut self, client: &HalClient, id: u64, response: Response) {
        let message = ServerMessage::Reply { id, result: ReplyResult::Ok(response) };
        for frame in self.0.seal_json(&message).unwrap() {
            client.on_binary(1, frame);
        }
    }
}

/// Start a request (an async fn sends when first polled, as a Kotlin
/// suspend call does at once); then finish it once its reply is in.
fn start<F: Future>(future: F) -> std::pin::Pin<Box<F>> {
    let mut future = Box::pin(future);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(future.as_mut().poll(&mut cx).is_pending());
    future
}

const CODE: &str = "0123456789abcdef0123456789abcdef";
const MAC_ID: &str = "0123456789abcdef";

#[test]
fn pairs_then_answers_requests() {
    let fake = Arc::new(Fake::default());
    let client = HalClient::new(fake.clone(), "Pixel".into(), false, false);
    let text = format!("HAL-PAIR-3 id={MAC_ID} code={CODE} ts=mac.tail.ts.net:7841");
    let link = parse_pairing_link(text, false).unwrap();
    client.set_server(link.paths.clone(), Credentials::PairingCode { code: link.code });
    assert_eq!(
        fake.take(),
        [
            Call::Open(1, "ws://mac.tail.ts.net:7841/v1/ws".into()),
            Call::Timer(1, 15_000),
            Call::Wake
        ]
    );
    assert_eq!(client.take_changes().connection, Some(ConnectionState::Connecting { attempt: 0 }));

    client.on_open(1);
    let calls = fake.take();
    let (reply, channel) = HostOpening::read(sent(&calls)[0]).unwrap().accept(CODE).unwrap();
    let mut mac = Mac(channel);
    client.on_binary(1, reply);
    let hello = mac.last(&fake.take());
    assert!(matches!(hello.request, Request::Hello { device_name: Some(_), .. }));
    let welcome = proto::Welcome {
        protocol: proto::PROTOCOL,
        host_name: "Studio".into(),
        host_version: "1".into(),
        device_id: "dev".into(),
        token: Some("tok".into()),
        mac_id: MAC_ID.into(),
        tailnet: Some("mac.tail.ts.net:7841".into()),
        lan_port: None,
        plugins: Vec::new(),
    };
    mac.reply(&client, hello.id, Response::Welcome(welcome));
    client.confirm_pairing(true);
    let calls = fake.take();
    let paired = Call::Paired(link.paths, "dev".into(), Secret::new("tok".into()), "Studio".into());
    assert!(calls.contains(&paired), "{calls:?}");

    // An async request: sent at once, resolved by the reply.
    let models = start(client.models(None));
    let request = mac.last(&fake.take());
    assert_eq!(request.request, Request::Models { cwd: None });
    mac.reply(&client, request.id, Response::Models { models: vec![] });
    assert_eq!(futures_executor::block_on(models).unwrap(), vec![]);

    let image = start(client.image("img".into()));
    let request = mac.last(&fake.take());
    let data_base64 = BASE64.encode([1, 2, 3]);
    mac.reply(&client, request.id, Response::Image { media_type: "image/png".into(), data_base64 });
    assert_eq!(futures_executor::block_on(image).unwrap().bytes, [1, 2, 3]);

    // Sends carry an op of their own, so a retry can't run twice.
    let send = start(client.send("t".into(), "hi".into(), vec![], false, "op-hi".into()));
    let request = mac.last(&fake.take());
    let Request::Send { op: Some(op), .. } = &request.request else { panic!("{request:?}") };
    assert_eq!(op, "op-hi");
    assert_eq!(client.cancel_held("op-hi".into()), Err(ClientError::AlreadySent));
    mac.reply(&client, request.id, Response::Done);
    futures_executor::block_on(send).unwrap();

    // Switching model, effort and mode are plain requests the Mac answers.
    let set_model = start(client.set_model("t".into(), "m".into(), Some("low".into())));
    let request = mac.last(&fake.take());
    assert_eq!(
        request.request,
        Request::SetModel { thread: "t".into(), model: "m".into(), effort: Some("low".into()) }
    );
    mac.reply(&client, request.id, Response::Done);
    futures_executor::block_on(set_model).unwrap();
    let set_effort = start(client.set_effort("t".into(), "max".into()));
    let request = mac.last(&fake.take());
    assert_eq!(request.request, Request::SetEffort { thread: "t".into(), effort: "max".into() });
    mac.reply(&client, request.id, Response::Done);
    futures_executor::block_on(set_effort).unwrap();
    let set_mode = start(client.set_mode("t".into(), PermissionMode::Plan));
    let request = mac.last(&fake.take());
    assert_eq!(
        request.request,
        Request::SetMode { thread: "t".into(), mode: proto::PermissionMode::Plan }
    );
    let refused = ServerMessage::Reply {
        id: request.id,
        result: ReplyResult::Error("This thread runs on Claude Code.".into()),
    };
    for frame in mac.0.seal_json(&refused).unwrap() {
        client.on_binary(1, frame);
    }
    let error = futures_executor::block_on(set_mode).unwrap_err();
    assert_eq!(error.to_string(), "This thread runs on Claude Code.");

    // Lost mid-request: the caller hears so instead of waiting forever.
    let stop = start(client.stop("t".into()));
    client.on_closed(1, None);
    let error = futures_executor::block_on(stop).unwrap_err();
    assert_eq!(error.to_string(), "The connection to the Mac was lost");
    let error = futures_executor::block_on(client.stop("t".into())).unwrap_err();
    assert_eq!(error.to_string(), "Not connected to the Mac");
}

/// A platform that calls back in from an effect gets its effects carried
/// out after the current ones, not deadlocked or dropped.
#[test]
fn reentrant_calls_queue_behind_the_drain() {
    struct Reenter {
        client: Mutex<Option<Arc<HalClient>>>,
        log: Mutex<Vec<String>>,
    }
    impl Platform for Reenter {
        fn open_socket(&self, conn: u64, _url: String) {
            self.log.lock().unwrap().push(format!("open {conn}"));
            let client = self.client.lock().unwrap().clone().unwrap();
            client.on_open(conn);
        }
        fn send_frame(&self, _conn: u64, frame: Vec<u8>) {
            let opening = HostOpening::read(&frame).is_ok();
            self.log.lock().unwrap().push(format!("send opening={opening}"));
        }
        fn close_socket(&self, _conn: u64) {}
        fn set_timer(&self, _timer: u64, _delay_ms: u64) {}
        fn paired(&self, _: MacPaths, _: String, _: Arc<Secret>, _: String) {}
        fn paths_changed(&self, _: MacPaths) {}
        fn wake(&self) {
            self.log.lock().unwrap().push("wake".into());
        }
    }
    let platform = Arc::new(Reenter { client: Mutex::new(None), log: Mutex::new(Vec::new()) });
    let client = HalClient::new(platform.clone(), "Pixel".into(), false, false);
    *platform.client.lock().unwrap() = Some(client.clone());
    let code = Secret::new(CODE.into());
    let paths =
        MacPaths { mac_id: MAC_ID.into(), tailnet: Some("m.tail.ts.net:1".into()), lan: None };
    client.set_server(paths, Credentials::PairingCode { code });
    assert_eq!(*platform.log.lock().unwrap(), ["open 1", "wake", "send opening=true"]);
    *platform.client.lock().unwrap() = None;
}

#[test]
fn pairing_text_is_read_by_the_protocols_rules() {
    let text =
        format!("HAL-PAIR-3 id={MAC_ID} code={CODE} ts=mac.tail.ts.net:7841 lan=192.168.1.5:7842");
    let paths = parse_pairing_link(text, false).unwrap().paths;
    assert_eq!(paths.tailnet.as_deref(), Some("mac.tail.ts.net:7841"));
    assert_eq!(paths.lan.as_deref(), Some("192.168.1.5:7842"));
    // A private LAN address (the emulator's 10.0.2.2) passes in release builds too.
    let lan = format!("HAL-PAIR-3 id={MAC_ID} code={CODE} lan=10.0.2.2:7841");
    assert!(parse_pairing_link(lan, false).is_some());
    // A Tailscale name outside .ts.net, or loopback, only in debug builds.
    let local = format!("HAL-PAIR-3 id={MAC_ID} code={CODE} ts=mac.local:7841");
    assert_eq!(parse_pairing_link(local.clone(), false), None);
    assert!(parse_pairing_link(local, true).is_some());
    let v2 = format!("HAL-PAIR-2 mac.tail.ts.net:7841 {CODE}");
    assert_eq!(parse_pairing_link(v2, true), None);
}
