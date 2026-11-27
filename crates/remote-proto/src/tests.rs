use serde_json::json;

use super::*;

fn round_trip<T>(value: &T) -> serde_json::Value
where
    T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug,
{
    let json = serde_json::to_value(value).unwrap();
    let back: T = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(&back, value);
    json
}

#[test]
fn requests_carry_their_id_beside_the_kind() {
    let hello = ClientMessage {
        id: 1,
        request: Request::Hello {
            protocol: PROTOCOL,
            mode: Mode::Full,
            device_name: Some("Pixel".into()),
        },
    };
    assert_eq!(
        round_trip(&hello),
        json!({"id": 1, "request": "hello", "protocol": 2, "mode": "full", "device_name": "Pixel"})
    );
    let new = ClientMessage {
        id: 2,
        request: Request::NewThread(NewThread {
            cwd: "/p".into(),
            prompt: "hi".into(),
            mode: Some(PermissionMode::AcceptEdits),
            ..NewThread::default()
        }),
    };
    assert_eq!(
        round_trip(&new),
        json!({"id": 2, "request": "new_thread", "cwd": "/p", "prompt": "hi", "mode": "accept_edits"})
    );
    let send = ClientMessage {
        id: 3,
        request: Request::Send {
            thread: "t".into(),
            text: "x".into(),
            images: vec![],
            queue: false,
            op: Some("o1".into()),
        },
    };
    assert_eq!(
        round_trip(&send),
        json!({"id": 3, "request": "send", "thread": "t", "text": "x", "op": "o1"})
    );
    assert_eq!(
        round_trip(&ClientMessage { id: 4, request: Request::Models { cwd: None } }),
        json!({"id": 4, "request": "models"})
    );
    assert_eq!(
        round_trip(&ClientMessage { id: 5, request: Request::Models { cwd: Some("/p".into()) } }),
        json!({"id": 5, "request": "models", "cwd": "/p"})
    );
}

#[test]
fn replies_are_ok_or_error() {
    let ok = ServerMessage::Reply {
        id: 7,
        result: ReplyResult::Ok(Response::ThreadStarted { thread: "t".into() }),
    };
    assert_eq!(
        round_trip(&ok),
        json!({"message": "reply", "id": 7, "ok": {"response": "thread_started", "thread": "t"}})
    );
    let error = ServerMessage::Reply { id: 8, result: ReplyResult::Error("no such thread".into()) };
    assert_eq!(round_trip(&error), json!({"message": "reply", "id": 8, "error": "no such thread"}));
    let done = ServerMessage::Reply { id: 9, result: ReplyResult::Ok(Response::Done) };
    assert_eq!(round_trip(&done), json!({"message": "reply", "id": 9, "ok": {"response": "done"}}));
}

#[test]
fn items_flatten_their_kind() {
    let event = ServerMessage::Event(Event::Items {
        thread: "t".into(),
        len: 2,
        items: vec![
            Item {
                id: 5,
                ix: 0,
                at: Some(100),
                kind: ItemKind::Assistant { text: "hi".into(), streaming: true },
            },
            Item {
                id: 6,
                ix: 1,
                at: None,
                kind: ItemKind::Tool(Tool {
                    name: "Bash".into(),
                    summary: "cargo test".into(),
                    input: r#"{"command":"cargo test"}"#.into(),
                    output: None,
                    permission: Some(Permission::Pending { description: None, can_remember: true }),
                    questions: vec![],
                    answers: vec![],
                    images: vec![],
                }),
            },
        ],
    });
    assert_eq!(
        round_trip(&event),
        json!({"message": "event", "event": "items", "thread": "t", "len": 2, "items": [
            {"id": 5, "ix": 0, "at": 100, "kind": "assistant", "text": "hi", "streaming": true},
            {"id": 6, "ix": 1, "kind": "tool", "name": "Bash", "summary": "cargo test",
             "input": "{\"command\":\"cargo test\"}",
             "permission": {"state": "pending", "can_remember": true}},
        ]})
    );
}

#[test]
fn unknown_events_and_item_kinds_are_skipped_not_refused() {
    let event: ServerMessage =
        serde_json::from_value(json!({"message": "event", "event": "from_the_future", "x": 1}))
            .unwrap();
    assert_eq!(event, ServerMessage::Event(Event::Unknown));
    let item: Item =
        serde_json::from_value(json!({"id": 1, "ix": 0, "kind": "hologram", "beams": 3})).unwrap();
    assert_eq!(item.kind, ItemKind::Unknown);
    // A field this side doesn't know yet is ignored too.
    let thread: ThreadSummary = serde_json::from_value(json!({
        "id": "t", "project": "/p", "cwd": "/p", "status": "running", "needs_input": false,
        "unseen": false, "updated_at": 1, "mood": "sunny"
    }))
    .unwrap();
    assert_eq!(thread.status, ThreadStatus::Running);
}

#[test]
fn pairing_links_survive_the_qr_code() {
    let code = "0123456789abcdef0123456789abcdef";
    let link = PairingLink { host: "mac.tail-1a2b.ts.net:47443".into(), code: code.into() };
    let text = link.to_string();
    assert_eq!(text, format!("HAL-PAIR-2 mac.tail-1a2b.ts.net:47443 {code}"));
    assert_eq!(PairingLink::parse(&text, Hosts::Tailnet), Some(link.clone()));
    assert_eq!(PairingLink::parse(&format!(" {text}\n"), Hosts::Tailnet), Some(link.clone()));
    assert_eq!(link.ws_url(), "ws://mac.tail-1a2b.ts.net:47443/v1/ws");
    // The code stays out of Debug output (and so out of logs).
    assert!(!format!("{link:?}").contains(code));
}

#[test]
fn pairing_links_are_read_strictly() {
    let code = "0123456789abcdef0123456789abcdef";
    let parse = |host: &str, hosts| PairingLink::parse(&format!("HAL-PAIR-2 {host} {code}"), hosts);
    for bad in [
        "mac.tail-1a2b.ts.net",            // no port
        "mac.tail-1a2b.ts.net:0",          // port 0
        "mac.tail-1a2b.ts.net:99999",      // not a port
        "mac.tail-1a2b.ts.net:+1",         // not digits
        "evil.com:443",                    // not the tailnet
        "ts.net:443",                      // no machine
        "mac.evil-ts.net:443",             // looks alike
        "Mac.tail-1a2b.ts.net:443",        // not canonical
        "user@mac.tail-1a2b.ts.net:443",   // userinfo
        "mac.tail-1a2b.ts.net:443/x",      // path
        "mac.tail-1a2b.ts.net.:443",       // trailing dot
        "http://mac.tail-1a2b.ts.net:443", // scheme
    ] {
        assert_eq!(parse(bad, Hosts::Tailnet), None, "{bad}");
    }
    assert!(parse("10.0.2.2:7841", Hosts::Any).is_some());
    assert_eq!(parse("10.0.2.2:7841", Hosts::Tailnet), None);
    let host = "mac.tail-1a2b.ts.net:1";
    for bad_code in
        ["short", &"g".repeat(32), &"A".repeat(32), &"a".repeat(65), &format!("{code} extra")]
    {
        let text = format!("HAL-PAIR-2 {host} {bad_code}");
        assert_eq!(PairingLink::parse(&text, Hosts::Tailnet), None, "{bad_code}");
    }
    for bad_prefix in ["halicarnassus://pair?host=x&code=y", "HAL-PAIR-1 mac.t.ts.net:1 x", ""] {
        assert_eq!(PairingLink::parse(bad_prefix, Hosts::Any), None);
    }
}

#[test]
fn unknown_responses_and_states_are_read_not_refused() {
    let reply: ServerMessage = serde_json::from_value(
        json!({"message": "reply", "id": 9, "ok": {"response": "new_thing", "x": 1}}),
    )
    .unwrap();
    assert_eq!(reply, ServerMessage::Reply { id: 9, result: ReplyResult::Ok(Response::Unknown) });
    let status: ThreadStatus = serde_json::from_value(json!("paused")).unwrap();
    assert_eq!(status, ThreadStatus::Unknown);
    let kind: NotificationKind = serde_json::from_value(json!("other")).unwrap();
    assert_eq!(kind, NotificationKind::Unknown);
    let permission: Permission = serde_json::from_value(json!({"state": "later"})).unwrap();
    assert_eq!(permission, Permission::Unknown);
}

#[test]
fn truncate_stops_on_a_character_boundary() {
    let mut short = "ok".to_owned();
    assert!(!truncate(&mut short));
    let mut long = "é".repeat(TEXT_LIMIT);
    assert!(truncate(&mut long));
    assert!(long.len() <= TEXT_LIMIT && long.len() >= TEXT_LIMIT - 1);
}

#[test]
fn unknown_requests_keep_their_id_for_the_error_reply() {
    let message: ClientMessage =
        serde_json::from_value(json!({"id": 3, "request": "future_thing", "x": 1})).unwrap();
    assert_eq!(message, ClientMessage { id: 3, request: Request::Unknown });
    let known: ClientMessage =
        serde_json::from_value(json!({"id": 4, "request": "models"})).unwrap();
    assert_eq!(known.request, Request::Models { cwd: None });
}

#[test]
fn welcome_debug_hides_the_token() {
    let welcome = Welcome {
        protocol: PROTOCOL,
        host_name: "Mac".into(),
        host_version: "1".into(),
        device_id: "d".into(),
        token: Some("SECRETTOKEN".into()),
    };
    let message =
        ServerMessage::Reply { id: 1, result: ReplyResult::Ok(Response::Welcome(welcome)) };
    let debug = format!("{message:?}");
    assert!(!debug.contains("SECRETTOKEN"), "{debug}");
    assert!(debug.contains("redacted"));
}
