//! A small client for the remote API (`src/remote/`), for trying it against
//! a test instance by hand. It pairs once and keeps the device in a file,
//! then runs one request and prints what comes back (events included) for a
//! while.
//!
//! ```sh
//! HAL_DATA_DIR=/tmp/hal-remote HAL_REMOTE_TCP=47490 HAL_BACKGROUND=1 target/debug/halicarnassus &
//! # Settings → Remote → Pair a device → Copy link; then Allow on the Mac when it asks.
//! cargo run --example remote_client -- pair 'HAL-PAIR-3 id=<mac id> code=<code> lan=<ip>:<port>'
//! cargo run --example remote_client -- watch 10
//! cargo run --example remote_client -- open <thread> 20 --watch 30
//! cargo run --example remote_client -- new /path/to/project "Say hi" --worktree try-it --mode ask
//! cargo run --example remote_client -- send <thread> "And again" --image shot.png
//! cargo run --example remote_client -- allow <thread> <item>
//! cargo run --example remote_client -- answer <thread> <item> "Which one?=The first"
//! cargo run --example remote_client -- image <ref> /tmp/out.png
//! cargo run --example remote_client -- --notifications watch 60
//! cargo run --example remote_client -- --features open <thread> 20
//! cargo run --example remote_client -- --features seen <thread>
//! cargo run --example remote_client -- --features detail <thread> <item> <rev> tool_output
//! ```
//!
//! Options: `--state <file>` (default `/tmp/hal-remote-client.json`) keeps the
//! address, device id and token; `--watch <secs>` how long to print events
//! after the reply (default 2); `--full` prints long messages whole; `--op <id>`
//! sends `new` or `send` as an op (send it twice: the second gets the first reply).

use std::{net::TcpStream, time::Duration};

use base64::Engine as _;
use hal_remote_proto::{
    self as proto, ClientMessage, Hosts, Mode, PROTOCOL, PairingLink, ReplyResult, Request,
    Response, ServerMessage,
    secure::{Auth, Channel, ClientHandshake},
};
use serde_json::json;
use tungstenite::{Message, WebSocket, stream::MaybeTlsStream};

/// A connection, and its channel once the handshake is done.
struct Socket {
    ws: WebSocket<MaybeTlsStream<TcpStream>>,
    channel: Option<Channel>,
}

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

struct Args {
    words: Vec<String>,
    state: String,
    watch: u64,
    mode: Mode,
    worktree: Option<String>,
    model: Option<String>,
    perm_mode: Option<String>,
    images: Vec<String>,
    queue: bool,
    op: Option<String>,
}

fn args() -> Args {
    let mut args = Args {
        words: Vec::new(),
        state: "/tmp/hal-remote-client.json".into(),
        watch: 2,
        mode: Mode::Full,
        worktree: None,
        model: None,
        perm_mode: None,
        images: Vec::new(),
        queue: false,
        op: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--state" => args.state = it.next().unwrap_or_default(),
            "--watch" => args.watch = it.next().and_then(|s| s.parse().ok()).unwrap_or(2),
            "--notifications" => args.mode = Mode::Notifications,
            "--worktree" => args.worktree = it.next(),
            "--model" => args.model = it.next(),
            "--mode" => args.perm_mode = it.next(),
            "--image" => args.images.extend(it.next()),
            "--queue" => args.queue = true,
            "--op" => args.op = it.next(),
            "--full" => FULL.store(true, std::sync::atomic::Ordering::Relaxed),
            "--features" => FEATURES.store(true, std::sync::atomic::Ordering::Relaxed),
            _ => args.words.push(arg),
        }
    }
    args
}

fn run() -> Result<(), String> {
    let args = args();
    let words: Vec<&str> = args.words.iter().map(String::as_str).collect();
    let mut ws = if let ["pair", link] = words.as_slice() {
        let link = PairingLink::parse(link, Hosts::Any).ok_or("not a pairing link")?;
        // The local network first, as the app does; then Tailscale.
        let urls: Vec<String> =
            link.lan.iter().chain(link.tailnet.iter()).map(|a| proto::ws_url(a)).collect();
        let (url, mut ws) = connect_first(&urls)?;
        let name = Some("remote_client".to_owned());
        let welcome = handshake(&mut ws, Auth::Pair, &link.code, args.mode, name)?;
        let token = welcome.token.clone().ok_or("no token")?;
        println!(
            "welcome: mac {} · tailnet {:?} · lan port {:?}",
            welcome.mac_id, welcome.tailnet, welcome.lan_port
        );
        let state =
            json!({ "urls": urls, "url": url, "device": welcome.device_id, "token": token });
        // It holds the token: the user's alone.
        {
            use std::{io::Write as _, os::unix::fs::OpenOptionsExt as _};
            let _ = std::fs::remove_file(&args.state);
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&args.state)
                .and_then(|mut file| file.write_all(state.to_string().as_bytes()))
                .map_err(|e| e.to_string())?;
        }
        println!(
            "paired as {} with {}; saved to {}",
            welcome.device_id, welcome.host_name, args.state
        );
        ws
    } else {
        let state: serde_json::Value = std::fs::read_to_string(&args.state)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .ok_or("pair first (`pair <link>`)")?;
        let urls: Vec<String> = state["urls"]
            .as_array()
            .map(|urls| urls.iter().filter_map(|u| u.as_str().map(str::to_owned)).collect())
            .unwrap_or_else(|| vec![state["url"].as_str().unwrap_or_default().to_owned()]);
        let device = state["device"].as_str().unwrap_or_default().to_owned();
        let token = state["token"].as_str().unwrap_or_default().to_owned();
        let (url, mut ws) = connect_first(&urls)?;
        println!("connected by {url}");
        let welcome =
            handshake(&mut ws, Auth::Device { device_id: device }, &token, args.mode, None)?;
        println!("welcome: {} {} ({})", welcome.host_name, welcome.host_version, welcome.device_id);
        ws
    };
    let req = match words.as_slice() {
        ["pair", _] | ["watch"] => None,
        ["watch", secs] => {
            return watch(&mut ws, secs.parse().unwrap_or(10));
        }
        ["models", cwd @ ..] => Some(Request::Models { cwd: cwd.first().map(|c| (*c).to_owned()) }),
        ["archived", query @ ..] => Some(Request::Archived {
            query: (!query.is_empty()).then(|| query.join(" ")),
            project: None,
            limit: None,
            offset: None,
            families: false,
            under: None,
        }),
        ["open", thread, rest @ ..] => Some(Request::OpenThread {
            thread: (*thread).into(),
            last: rest.first().and_then(|n| n.parse().ok()).unwrap_or(20),
        }),
        ["earlier", thread, before, count] => Some(Request::EarlierItems {
            thread: (*thread).into(),
            before: before.parse().map_err(|_| "item id")?,
            count: count.parse().map_err(|_| "count")?,
        }),
        ["new", cwd, prompt @ ..] => {
            let images = upload_all(&mut ws, &args.images)?;
            let mode = args.perm_mode.as_deref().map(|m| {
                serde_json::from_value(json!(m)).expect("auto|ask|accept_edits|plan|full_access")
            });
            Some(Request::NewThread(proto::NewThread {
                mentions: Vec::new(),
                cwd: (*cwd).into(),
                prompt: prompt.join(" "),
                images,
                worktree: args.worktree.clone(),
                new_worktree: false,
                model: args.model.clone(),
                account: None,
                effort: None,
                mode,
                title: None,
                projectless: false,
                op: args.op.clone(),
                role: None,
            }))
        }
        ["send", thread, text @ ..] => {
            let images = upload_all(&mut ws, &args.images)?;
            Some(Request::Send {
                mentions: Vec::new(),
                thread: (*thread).into(),
                text: text.join(" "),
                images,
                queue: args.queue,
                op: args.op.clone(),
            })
        }
        ["stop", thread] => Some(Request::Stop { thread: (*thread).into() }),
        ["seen", thread] => Some(Request::MarkSeen { thread: (*thread).into() }),
        ["detail", thread, item, rev, part, rest @ ..] => {
            Some(Request::ItemDetail(proto::DetailRequest {
                thread: (*thread).into(),
                item: item.parse().map_err(|_| "item id")?,
                rev: rev.parse().map_err(|_| "revision")?,
                part: serde_json::from_value(json!(part))
                    .map_err(|_| "tool_input|tool_output|sub_steps")?,
                offset: rest.first().and_then(|n| n.parse().ok()).unwrap_or(0),
            }))
        }
        [verb @ ("allow" | "deny" | "always"), thread, item] => Some(Request::AnswerPermission {
            thread: (*thread).into(),
            item: item.parse().map_err(|_| "item id")?,
            allow: *verb != "deny",
            remember: *verb == "always",
        }),
        ["answer", thread, item, answers @ ..] => Some(Request::AnswerQuestion {
            thread: (*thread).into(),
            item: item.parse().map_err(|_| "item id")?,
            answers: answers
                .iter()
                .filter_map(|a| a.split_once('='))
                .map(|(q, a)| proto::Answer { question: q.into(), answer: a.into() })
                .collect(),
        }),
        ["image", image, out] => {
            let reply = request(
                &mut ws,
                50,
                Request::Image { image: proto::ImageRef((*image).into()), max_px: None },
            )?;
            if let Response::Image { media_type, data_base64, .. } = reply {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data_base64)
                    .map_err(|e| e.to_string())?;
                std::fs::write(out, &bytes).map_err(|e| e.to_string())?;
                println!("wrote {} bytes of {media_type} to {out}", bytes.len());
            }
            return Ok(());
        }
        other => return Err(format!("don't know {other:?}")),
    };
    if let Some(req) = req {
        let reply = request(&mut ws, 100, req)?;
        println!("reply: {}", short(&serde_json::to_string(&reply).unwrap_or_default()));
    }
    watch(&mut ws, args.watch)
}

/// The first of `urls` that answers, and its socket.
fn connect_first(urls: &[String]) -> Result<(String, Socket), String> {
    let mut last = "the link names no address".to_owned();
    for url in urls {
        match connect(url) {
            Ok(ws) => return Ok((url.clone(), ws)),
            Err(err) => last = err,
        }
    }
    Err(last)
}

fn connect(url: &str) -> Result<Socket, String> {
    let (ws, _) = tungstenite::connect(url).map_err(|e| format!("{url}: {e}"))?;
    if let MaybeTlsStream::Plain(stream) = ws.get_ref() {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    }
    Ok(Socket { ws, channel: None })
}

/// The Noise handshake, then the Hello. Pairing prints the six digits to
/// check against the Mac's and waits for its Allow.
fn handshake(
    socket: &mut Socket,
    auth: Auth,
    secret: &str,
    mode: Mode,
    device_name: Option<String>,
) -> Result<proto::Welcome, String> {
    let pairing = auth == Auth::Pair;
    let (handshake, opening) = ClientHandshake::start(auth, secret).map_err(|e| e.to_string())?;
    socket.ws.send(Message::binary(opening)).map_err(|e| e.to_string())?;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let reply = loop {
        if std::time::Instant::now() > deadline {
            return Err("no answer to the opening".into());
        }
        match socket.ws.read() {
            Ok(Message::Binary(reply)) => break reply,
            Ok(Message::Text(text)) => return Err(format!("refused: {text}")),
            Ok(Message::Close(_)) => return Err("closed without an answer".into()),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(e) => return Err(e.to_string()),
        }
    };
    let (channel, reveal) = handshake.finish(&reply).map_err(|e| format!("not our Mac: {e}"))?;
    if pairing {
        println!("pairing code: {} (allow it on the Mac)", channel.pairing_code().unwrap_or("?"));
    }
    socket.channel = Some(channel);
    socket.ws.send(Message::binary(reveal)).map_err(|e| e.to_string())?;
    // `--features`: ask for everything this build knows, as the desktop will.
    let features = if FEATURES.load(std::sync::atomic::Ordering::Relaxed) {
        proto::Feature::ALL.to_vec()
    } else {
        Vec::new()
    };
    let hello = Request::Hello { protocol: PROTOCOL, mode, device_name, features };
    match request(socket, 1, hello)? {
        Response::Welcome(welcome) => Ok(welcome),
        other => Err(format!("expected a welcome: {other:?}")),
    }
}

fn upload_all(ws: &mut Socket, paths: &[String]) -> Result<Vec<proto::Upload>, String> {
    paths
        .iter()
        .enumerate()
        .map(|(i, path)| {
            let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
            let media_type = if path.ends_with(".png") { "image/png" } else { "image/jpeg" };
            let reply = request(
                ws,
                10 + i as u64,
                Request::Upload {
                    name: path.rsplit('/').next().unwrap_or(path).into(),
                    media_type: media_type.into(),
                    data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
                },
            )?;
            match reply {
                Response::Uploaded { upload } => Ok(upload),
                other => Err(format!("expected an upload: {other:?}")),
            }
        })
        .collect()
}

/// Send a request and wait for its reply, printing events meanwhile.
fn request(ws: &mut Socket, id: u64, request: Request) -> Result<Response, String> {
    let channel = ws.channel.as_mut().ok_or("no channel")?;
    let frames = channel.seal_json(&ClientMessage { id, request }).map_err(|e| e.to_string())?;
    for frame in frames {
        ws.ws.send(Message::binary(frame)).map_err(|e| e.to_string())?;
    }
    // Long enough for the user to allow a pairing.
    let deadline = std::time::Instant::now() + Duration::from_secs(150);
    while std::time::Instant::now() < deadline {
        match next(ws)? {
            Some(ServerMessage::Reply { id: got, result }) if got == id => {
                return match result {
                    ReplyResult::Ok(response) => Ok(response),
                    ReplyResult::Error(err) => Err(format!("refused: {err}")),
                };
            }
            Some(other) => print_message(&other),
            None => {}
        }
    }
    Err("no reply".into())
}

/// Print what comes for `secs` seconds.
fn watch(ws: &mut Socket, secs: u64) -> Result<(), String> {
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    while std::time::Instant::now() < deadline {
        if let Some(message) = next(ws)? {
            print_message(&message);
        }
    }
    Ok(())
}

/// The next message, `None` after a quiet half second.
fn next(ws: &mut Socket) -> Result<Option<ServerMessage>, String> {
    match ws.ws.read() {
        Ok(Message::Binary(frame)) => {
            let channel = ws.channel.as_mut().ok_or("no channel")?;
            channel.open_json(&frame).map_err(|e| format!("broken channel: {e}"))
        }
        Ok(Message::Close(frame)) => Err(format!("closed: {frame:?}")),
        Ok(_) => Ok(None),
        Err(tungstenite::Error::Io(e))
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e.to_string()),
    }
}

fn print_message(message: &ServerMessage) {
    println!("{}", short(&serde_json::to_string(message).unwrap_or_default()));
}

/// `--full`: print messages whole.
static FULL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// `--features`: the hello asks for every protocol feature.
static FEATURES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn short(text: &str) -> String {
    if FULL.load(std::sync::atomic::Ordering::Relaxed) || text.chars().count() <= 400 {
        return text.to_owned();
    }
    let cut: String = text.chars().take(400).collect();
    format!("{cut}… ({} chars)", text.len())
}
