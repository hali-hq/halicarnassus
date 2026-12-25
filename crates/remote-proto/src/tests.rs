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
            features: Vec::new(),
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
    let auto_wt = ClientMessage {
        id: 21,
        request: Request::NewThread(NewThread {
            cwd: "/p".into(),
            prompt: "hi".into(),
            new_worktree: true,
            ..NewThread::default()
        }),
    };
    assert_eq!(
        round_trip(&auto_wt),
        json!({"id": 21, "request": "new_thread", "cwd": "/p", "prompt": "hi", "new_worktree": true})
    );
    let legacy_project: Project =
        serde_json::from_value(json!({"path": "/p", "name": "p", "threads": []})).unwrap();
    assert_eq!(legacy_project.git, None);
    let git_project = Project {
        path: "/p".into(),
        name: "p".into(),
        icon: None,
        threads: vec![],
        git: Some(true),
        projectless: false,
        orchestrate: None,
    };
    assert_eq!(
        round_trip(&git_project),
        json!({"path": "/p", "name": "p", "threads": [], "git": true})
    );
    let send = ClientMessage {
        id: 3,
        request: Request::Send {
            mentions: Vec::new(),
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
fn a_secret_answer_keeps_its_value_out_of_debug() {
    let answer = ClientMessage {
        id: 3,
        request: Request::AnswerSecret {
            thread: "t".into(),
            secret: "7".into(),
            value: Some(SecretValue("s3ntinel".into())),
        },
    };
    assert_eq!(
        round_trip(&answer),
        json!({"id": 3, "request": "answer_secret", "thread": "t", "secret": "7", "value": "s3ntinel"})
    );
    assert!(!format!("{answer:?}").contains("s3ntinel"));
}

/// A model's icon and group are optional both ways: a new computer's reach
/// an older app (which reads past them), and an older computer's model,
/// which has neither, reads as no icon (`bot`) and no group.
#[test]
fn model_icons_and_groups_are_optional_both_ways() {
    let new = Model {
        value: "hal.pi:openrouter/m".into(),
        display_name: "M".into(),
        description: String::new(),
        provider: "Pi".into(),
        effort_levels: Vec::new(),
        default: false,
        icon: Some("bot".into()),
        group: Some("OpenRouter".into()),
        modes: vec![PermissionMode::FullAccess],
    };
    let json = round_trip(&new);
    assert_eq!((json["icon"].as_str(), json["group"].as_str()), (Some("bot"), Some("OpenRouter")));
    assert_eq!(json["modes"], json!(["full_access"]));

    /// `Model` as an older app has it.
    #[derive(Deserialize)]
    #[expect(dead_code, reason = "only that it parses matters")]
    struct OldModel {
        value: String,
        display_name: String,
        description: String,
        provider: String,
        effort_levels: Vec<String>,
        default: bool,
    }
    let old: OldModel = serde_json::from_value(json).expect("an older app reads it");
    assert_eq!(old.value, "hal.pi:openrouter/m");

    let from_old = json!({"value": "hal.codex:gpt-6", "display_name": "GPT-6", "description": "",
        "provider": "Codex", "effort_levels": [], "default": true});
    let model: Model = serde_json::from_value(from_old).expect("an older computer's reads");
    assert_eq!((model.icon, model.group), (None, None));
    assert!(model.modes.is_empty(), "an older computer's model: every mode");
    let plain = Model { icon: None, group: None, modes: Vec::new(), ..new };
    let json = serde_json::to_value(&plain).unwrap();
    assert!(
        json.get("icon").is_none() && json.get("group").is_none() && json.get("modes").is_none(),
        "{json}"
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
fn notify_and_withdraw_events_round_trip() {
    let notify = ServerMessage::Event(Event::Notify(Notification {
        thread: "t1".into(),
        kind: NotificationKind::NeedsInput,
        title: "Build".into(),
        body: "Bash: cargo test".into(),
    }));
    assert_eq!(
        round_trip(&notify),
        json!({
            "message": "event",
            "event": "notify",
            "thread": "t1",
            "kind": "needs_input",
            "title": "Build",
            "body": "Bash: cargo test",
        })
    );
    let withdraw = ServerMessage::Event(Event::WithdrawNotify { thread: "t1".into() });
    assert_eq!(
        round_trip(&withdraw),
        json!({"message": "event", "event": "withdraw_notify", "thread": "t1"})
    );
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
                kind: ItemKind::Assistant { text: "hi".into(), streaming: true, images: vec![] },
                meta: None,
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
                    image_captions: vec![],
                    documents: vec![],
                }),
                meta: None,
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
fn tool_image_captions_are_optional_both_ways() {
    // From an older Mac: no captions.
    let Item { kind: ItemKind::Tool(old), .. } = serde_json::from_value(json!({
        "id": 1, "ix": 0, "kind": "tool", "name": "mcp__hal__hal", "summary": "", "input": "{}",
        "images": ["f:1"]
    }))
    .unwrap() else {
        panic!("a tool item")
    };
    assert!(old.image_captions.is_empty());
    let mut item = tool_item(None);
    let ItemKind::Tool(tool) = &mut item.kind else { unreachable!() };
    tool.images = vec![ImageRef("f:1".into()), ImageRef("f:2".into())];
    tool.image_captions = vec!["Tabs, dark".into(), String::new()];
    let wire = round_trip(&item);
    assert_eq!(wire["images"], json!(["f:1", "f:2"]));
    assert_eq!(wire["image_captions"], json!(["Tabs, dark", ""]));
    // Without captions, the item is what it was.
    let ItemKind::Tool(tool) = &mut item.kind else { unreachable!() };
    tool.image_captions.clear();
    assert!(round_trip(&item).get("image_captions").is_none());
    // An older app's copy of the type ignores the field it doesn't know.
    #[derive(Deserialize)]
    struct OldTool {
        images: Vec<ImageRef>,
    }
    let old: OldTool = serde_json::from_value(wire).unwrap();
    assert_eq!(old.images.len(), 2);
}

#[test]
fn reply_image_links_are_optional_both_ways() {
    // From an older Mac: no images.
    let old: Item = serde_json::from_value(
        json!({"id": 1, "ix": 0, "kind": "assistant", "text": "hi", "streaming": false}),
    )
    .unwrap();
    assert_eq!(
        old.kind,
        ItemKind::Assistant { text: "hi".into(), streaming: false, images: vec![] }
    );
    let linked = Item {
        id: 2,
        ix: 1,
        at: None,
        kind: ItemKind::Assistant {
            text: "[shot](/tmp/a.png)".into(),
            streaming: false,
            images: vec![LinkedImage {
                target: "/tmp/a.png".into(),
                image: ImageRef("f:1".into()),
            }],
        },
        meta: None,
    };
    let wire = round_trip(&linked);
    assert_eq!(wire["images"], json!([{"target": "/tmp/a.png", "image": "f:1"}]));
    // An older app's copy of the type ignores the field it doesn't know.
    #[derive(Deserialize)]
    struct OldAssistant {
        text: String,
        streaming: bool,
    }
    let old: OldAssistant = serde_json::from_value(wire).unwrap();
    assert_eq!((old.text.as_str(), old.streaming), ("[shot](/tmp/a.png)", false));
}

#[test]
fn plugin_names_arrive_as_an_event_older_apps_skip() {
    let plugins = vec![PluginName { id: "halicarnassus.tasks".into(), name: "Tasks".into() }];
    let event = ServerMessage::Event(Event::Plugins { plugins });
    let wire = serde_json::to_value(&event).unwrap();
    assert_eq!(
        wire,
        json!({"message": "event", "event": "plugins",
            "plugins": [{"id": "halicarnassus.tasks", "name": "Tasks"}]})
    );
    assert_eq!(serde_json::from_value::<ServerMessage>(wire.clone()).unwrap(), event);
    // An app from before the event: the same fallback, so it's skipped.
    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(tag = "event", rename_all = "snake_case")]
    enum Older {
        ThreadRemoved {
            thread: String,
        },
        #[serde(other)]
        Unknown,
    }
    assert_eq!(serde_json::from_value::<Older>(wire).unwrap(), Older::Unknown);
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

const MAC: &str = "0123456789abcdef";
const CODE: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn pairing_links_survive_the_qr_code() {
    let link = PairingLink {
        mac_id: MAC.into(),
        code: CODE.into(),
        tailnet: Some("mac.tail-1a2b.ts.net:47443".into()),
        lan: Some("192.168.1.20:47442".into()),
    };
    let text = link.to_string();
    assert_eq!(
        text,
        format!(
            "HAL-PAIR-3 id={MAC} code={CODE} ts=mac.tail-1a2b.ts.net:47443 lan=192.168.1.20:47442"
        )
    );
    assert_eq!(PairingLink::parse(&text, Hosts::Strict), Some(link.clone()));
    assert_eq!(PairingLink::parse(&format!(" {text}\n"), Hosts::Strict), Some(link.clone()));
    // Either path alone will do.
    for (tailnet, lan) in [(true, false), (false, true)] {
        let one = PairingLink {
            tailnet: link.tailnet.clone().filter(|_| tailnet),
            lan: link.lan.clone().filter(|_| lan),
            ..link.clone()
        };
        assert_eq!(PairingLink::parse(&one.to_string(), Hosts::Strict), Some(one));
    }
    assert_eq!(ws_url("192.168.1.20:47442"), "ws://192.168.1.20:47442/v1/ws");
    // The code stays out of Debug output (and so out of logs).
    assert!(!format!("{link:?}").contains(CODE));
}

#[test]
fn pairing_links_are_read_strictly() {
    let parse = |fields: &str, hosts| PairingLink::parse(&format!("HAL-PAIR-3 {fields}"), hosts);
    let base = format!("id={MAC} code={CODE}");
    for bad_ts in [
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
        assert_eq!(parse(&format!("{base} ts={bad_ts}"), Hosts::Strict), None, "{bad_ts}");
    }
    for bad_lan in [
        "8.8.8.8:47442",       // public
        "127.0.0.1:47442",     // loopback (release)
        "192.168.1.20",        // no port
        "192.168.1.20:0",      // port 0
        "192.168.01.20:47442", // not canonical
        "[2001:db8::1]:47442", // public IPv6
        "[fe80::1]:47442",     // link-local
        "printer.local:47442", // a name
    ] {
        assert_eq!(parse(&format!("{base} lan={bad_lan}"), Hosts::Strict), None, "{bad_lan}");
    }
    assert!(parse(&format!("{base} lan=[fd12:3456::1]:47442"), Hosts::Strict).is_some());
    assert!(parse(&format!("{base} lan=172.20.0.5:1"), Hosts::Strict).is_some());
    assert!(parse(&format!("{base} lan=172.32.0.5:1"), Hosts::Strict).is_none());
    // Debug builds: the emulator's host and loopback.
    assert!(parse(&format!("{base} ts=10.0.2.2:7841"), Hosts::Any).is_some());
    assert!(parse(&format!("{base} ts=10.0.2.2:7841"), Hosts::Strict).is_none());
    assert!(parse(&format!("{base} lan=127.0.0.1:7841"), Hosts::Any).is_some());
    // The fields themselves.
    let ts = "ts=mac.t.ts.net:1";
    for bad in [
        format!("code={CODE} {ts}"),                           // no id
        format!("id={MAC} {ts}"),                              // no code
        base.clone(),                                          // no path
        format!("id={} code={CODE} {ts}", &MAC[1..]),          // short id
        format!("id={} code={CODE} {ts}", MAC.to_uppercase()), // uppercase
        format!("id={MAC} code={} {ts}", "A".repeat(32)),      // uppercase code
        format!("id={MAC} code=short {ts}"),
        format!("id={MAC} code={} {ts}", "a".repeat(65)),
        format!("{base} {ts} {ts}"),    // repeated
        format!("{base} {ts} extra=1"), // unknown field
        format!("{base}  {ts}"),        // double space
        format!("{base} {ts} code"),    // no value
    ] {
        assert_eq!(parse(&bad, Hosts::Any), None, "{bad}");
    }
    for bad_prefix in ["HAL-PAIR-2 mac.t.ts.net:1 x", "halicarnassus://pair?host=x&code=y", ""] {
        assert_eq!(PairingLink::parse(bad_prefix, Hosts::Any), None);
    }
}

#[test]
fn lan_addresses_are_private_and_canonical() {
    for ok in ["10.1.2.3:80", "172.16.0.1:80", "192.168.0.1:65535", "[fd00::1]:80", "[fc00::1]:80"]
    {
        assert!(lan_addr_ok(ok), "{ok}");
    }
    for bad in
        ["1.1.1.1:80", "100.64.0.1:80", "169.254.1.1:80", "[::1]:80", "10.1.2.3:0", "10.1.2.3"]
    {
        assert!(!lan_addr_ok(bad), "{bad}");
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
    // A phone older than `Asked` reads it as a plain notification.
    #[derive(serde::Deserialize, Debug, PartialEq)]
    #[serde(rename_all = "snake_case")]
    enum OldKind {
        Finished,
        NeedsInput,
        Failed,
        #[serde(other)]
        Unknown,
    }
    let asked = serde_json::to_value(NotificationKind::Asked).unwrap();
    assert_eq!(asked, json!("asked"));
    assert_eq!(serde_json::from_value::<OldKind>(asked).unwrap(), OldKind::Unknown);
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
        mac_id: MAC.into(),
        tailnet: None,
        lan_port: Some(47442),
        plugins: Vec::new(),
        catalog: None,
        computer_catalog: None,
        token: Some("SECRETTOKEN".into()),
        features: Vec::new(),
    };
    let message =
        ServerMessage::Reply { id: 1, result: ReplyResult::Ok(Response::Welcome(welcome)) };
    let debug = format!("{message:?}");
    assert!(!debug.contains("SECRETTOKEN"), "{debug}");
    assert!(debug.contains("redacted"));
}

#[test]
fn welcome_plugins_are_optional() {
    let older = json!({"protocol": PROTOCOL, "host_name": "Mac", "host_version": "1",
        "device_id": "d", "mac_id": MAC});
    let welcome: Welcome = serde_json::from_value(older.clone()).unwrap();
    assert!(welcome.plugins.is_empty());
    assert_eq!(serde_json::to_value(&welcome).unwrap(), older, "and left out when empty");
    let mut newer = older;
    newer["plugins"] = json!([{"id": "halicarnassus.github-pr", "name": "GitHub PR"}]);
    let welcome: Welcome = serde_json::from_value(newer).unwrap();
    assert_eq!(
        welcome.plugins,
        [PluginName { id: "halicarnassus.github-pr".into(), name: "GitHub PR".into() }]
    );
}

#[test]
fn welcome_paths_are_checked_like_the_link() {
    assert!(tailnet_addr_ok("mac.tail-1a2b.ts.net:47443", Hosts::Strict));
    for bad in ["evil.com:80", "1.2.3.4:80", "mac.tail-1a2b.ts.net", "mac.tail.ts.net:0"] {
        assert!(!tailnet_addr_ok(bad, Hosts::Strict), "{bad}");
    }
    assert!(tailnet_addr_ok("10.0.2.2:7841", Hosts::Any));
    assert!(mac_id_ok(MAC));
    assert!(!mac_id_ok(&MAC.to_uppercase()) && !mac_id_ok(&MAC[1..]));
}

fn plain_summary() -> ThreadSummary {
    ThreadSummary {
        id: "t".into(),
        title: None,
        project: "/p".into(),
        cwd: "/p".into(),
        branch: None,
        worktree_status: None,
        status: ThreadStatus::Idle,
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
        effort_levels: vec![],
        provider: None,
        started: false,
        account: None,
        provider_account: None,
        mode: None,
        context: None,
        outbox: vec![],
        secret_requests: vec![],
        archived_at: None,
        archive_gen: None,
        cache_expires_at: None,
        cache_ttl: None,
        env: Default::default(),
    }
}

#[test]
fn summaries_say_where_a_worker_reports() {
    // An older Mac's summary has none, and a summary without one leaves it out.
    let plain = round_trip(&plain_summary());
    assert!(plain.get("reports_to").is_none());
    let old: ThreadSummary = serde_json::from_value(plain).unwrap();
    assert_eq!(old.reports_to, None);
    let address = "reply:00112233445566778899aabbccddeeff:t-1";
    let worker = ThreadSummary { reports_to: Some(address.into()), ..plain_summary() };
    assert_eq!(round_trip(&worker)["reports_to"], json!(address));
}

#[test]
fn summaries_carry_a_status_line() {
    // An older Mac's summary has none, and a summary without one leaves it out.
    let plain = round_trip(&plain_summary());
    assert!(plain.get("status_line").is_none());
    let old: ThreadSummary = serde_json::from_value(plain).unwrap();
    assert_eq!(old.status_line, None);
    let line = ThreadSummary { status_line: Some("Bash: cargo test".into()), ..plain_summary() };
    let wire = round_trip(&line);
    assert_eq!(wire["status_line"], json!("Bash: cargo test"));
    assert_eq!(serde_json::from_value::<ThreadSummary>(wire.clone()).unwrap(), line);
    // An older app's copy of the type ignores the field it doesn't know.
    #[derive(Deserialize)]
    struct OldSummary {
        id: String,
    }
    assert_eq!(serde_json::from_value::<OldSummary>(wire).unwrap().id, "t");
}

#[test]
fn summaries_say_which_question_a_turn_ended_on() {
    // An older Mac's summary has none, and a summary without one leaves it out.
    let plain = round_trip(&plain_summary());
    assert!(plain.get("asked").is_none());
    let old: ThreadSummary = serde_json::from_value(plain).unwrap();
    assert_eq!(old.asked, None);
    for item in [0, 42] {
        let asked = ThreadSummary { asked: Some(item), ..plain_summary() };
        let wire = round_trip(&asked);
        assert_eq!(wire["asked"], json!(item));
        assert_eq!(serde_json::from_value::<ThreadSummary>(wire.clone()).unwrap(), asked);
        // An older app's copy of the type ignores the field it doesn't know.
        #[derive(Deserialize)]
        struct OldSummary {
            id: String,
            unseen: bool,
        }
        let old: OldSummary = serde_json::from_value(wire).unwrap();
        assert_eq!((old.id.as_str(), old.unseen), ("t", false));
    }
}

#[test]
fn summaries_carry_provider_and_started() {
    let summary =
        ThreadSummary { provider: Some("Claude Code".into()), started: true, ..plain_summary() };
    let wire = round_trip(&summary);
    assert_eq!(wire["provider"], "Claude Code");
    assert_eq!(wire["started"], true);
    let back: ThreadSummary = serde_json::from_value(wire).unwrap();
    assert_eq!(back, summary);
}

#[test]
fn summaries_from_an_older_mac_have_no_model_details_or_context() {
    let old = json!({
        "id": "t", "project": "/p", "cwd": "/p", "status": "idle",
        "needs_input": false, "unseen": false, "updated_at": 1
    });
    let summary: ThreadSummary = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(summary, plain_summary());
    // And a summary with none of them reads as the old one did.
    assert_eq!(round_trip(&plain_summary()), old);
}

#[test]
fn summaries_carry_the_prompt_cache_and_extra_environment() {
    let summary = ThreadSummary {
        cache_expires_at: Some(1_800_000_300),
        cache_ttl: Some(300),
        env: [("API_BASE".to_owned(), "https://api.example.com".to_owned())].into(),
        ..plain_summary()
    };
    let wire = round_trip(&summary);
    assert_eq!(wire["cache_expires_at"], 1_800_000_300_u64);
    assert_eq!(wire["cache_ttl"], 300);
    assert_eq!(wire["env"]["API_BASE"], "https://api.example.com");
    let back: ThreadSummary = serde_json::from_value(wire).unwrap();
    assert_eq!(back, summary);
}

#[test]
fn summaries_carry_pending_question_and_background_counts() {
    let summary = ThreadSummary {
        needs_input: true,
        pending_question: true,
        bg_agents: 2,
        bg_commands: 1,
        background: true,
        ..plain_summary()
    };
    let wire = round_trip(&summary);
    assert_eq!(wire["pending_question"], true);
    assert_eq!(wire["bg_agents"], 2);
    assert_eq!(wire["bg_commands"], 1);
    assert_eq!(wire["background"], true);
    let back: ThreadSummary = serde_json::from_value(wire).unwrap();
    assert_eq!(back, summary);
}

#[test]
fn summaries_carry_effort_mode_and_context() {
    let summary = ThreadSummary {
        model: Some("hal.claude:opus".into()),
        model_id: Some("hal.claude:claude-opus-5-5".into()),
        model_name: Some("Opus 5.5".into()),
        effort: Some("medium".into()),
        effort_levels: vec!["low".into(), "medium".into(), "high".into()],
        mode: Some(PermissionMode::AcceptEdits),
        context: Some(ContextUsage {
            total_tokens: 52_000,
            max_tokens: 200_000,
            auto_compact_at: Some(167_000),
            slices: vec![
                ContextSlice {
                    id: "messages".into(),
                    name: "Messages".into(),
                    tokens: 40_000,
                    kind: ContextKind::Used,
                },
                ContextSlice {
                    id: "free_space".into(),
                    name: "Free space".into(),
                    tokens: 148_000,
                    kind: ContextKind::Free,
                },
            ],
            message_parts: vec![ContextPart { name: "Tool results".into(), tokens: 30_000 }],
        }),
        outbox: vec![
            Outgoing {
                id: 1,
                text: "check tests too".into(),
                state: OutgoingState::Steering,
                attachments: 0,
                sender: None,
                unconfirmed: false,
            },
            Outgoing {
                id: 2,
                text: "then push".into(),
                state: OutgoingState::Queued,
                attachments: 2,
                sender: Some("Pixel 9".into()),
                unconfirmed: false,
            },
        ],
        ..plain_summary()
    };
    let json = round_trip(&summary);
    assert_eq!(json["effort"], "medium");
    assert_eq!(json["mode"], "accept_edits");
    assert_eq!(json["model_name"], "Opus 5.5");
    assert_eq!(json["context"]["max_tokens"], 200_000);
    assert_eq!(json["context"]["slices"][1]["kind"], "free");
    assert_eq!(json["context"]["message_parts"][0]["tokens"], 30_000);
    // An older app reads it all the same, skipping what it doesn't know.
    #[derive(Deserialize)]
    struct OldSummary {
        id: String,
        model: Option<String>,
    }
    let old: OldSummary = serde_json::from_value(json).unwrap();
    assert_eq!((old.id.as_str(), old.model.as_deref()), ("t", Some("hal.claude:opus")));
}

#[test]
fn unknown_modes_and_context_kinds_are_read_not_refused() {
    let summary: ThreadSummary = serde_json::from_value(json!({
        "id": "t", "project": "/p", "cwd": "/p", "status": "idle",
        "needs_input": false, "unseen": false, "updated_at": 1,
        "mode": "yolo",
        "context": {"total_tokens": 1, "max_tokens": 2,
                    "slices": [{"id": "x", "name": "X", "tokens": 1, "kind": "sideways"}]}
    }))
    .unwrap();
    assert_eq!(summary.mode, Some(PermissionMode::Unknown));
    let context = summary.context.unwrap();
    assert_eq!(context.slices[0].kind, ContextKind::Unknown);
    assert_eq!(context.auto_compact_at, None);
}

#[test]
fn model_effort_and_mode_changes_are_requests() {
    let set_model = ClientMessage {
        id: 1,
        request: Request::SetModel {
            thread: "t".into(),
            model: "hal.claude:claude-sonnet-5-5".into(),
            effort: Some("high".into()),
            handover: false,
            account: Some("work".into()),
        },
    };
    assert_eq!(
        round_trip(&set_model),
        json!({"id": 1, "request": "set_model", "thread": "t",
               "model": "hal.claude:claude-sonnet-5-5", "effort": "high", "account": "work"})
    );
    let bare = ClientMessage {
        id: 2,
        request: Request::SetModel {
            thread: "t".into(),
            model: "m".into(),
            effort: None,
            handover: false,
            account: None,
        },
    };
    assert_eq!(
        round_trip(&bare),
        json!({"id": 2, "request": "set_model", "thread": "t", "model": "m"})
    );
    let handover = ClientMessage {
        id: 4,
        request: Request::SetModel {
            thread: "t".into(),
            model: "hal.codex:gpt".into(),
            effort: None,
            handover: true,
            account: None,
        },
    };
    assert_eq!(
        round_trip(&handover),
        json!({"id": 4, "request": "set_model", "thread": "t",
               "model": "hal.codex:gpt", "handover": true})
    );
    let effort = ClientMessage {
        id: 3,
        request: Request::SetEffort { thread: "t".into(), effort: "low".into() },
    };
    assert_eq!(
        round_trip(&effort),
        json!({"id": 3, "request": "set_effort", "thread": "t", "effort": "low"})
    );
    let mode = ClientMessage {
        id: 4,
        request: Request::SetMode { thread: "t".into(), mode: PermissionMode::Plan },
    };
    assert_eq!(
        round_trip(&mode),
        json!({"id": 4, "request": "set_mode", "thread": "t", "mode": "plan"})
    );
    // An older Mac reads them as requests it doesn't know, and says so.
    #[derive(Deserialize)]
    #[serde(tag = "request", rename_all = "snake_case")]
    enum OldRequest {
        Stop {
            #[expect(dead_code, reason = "only its tag is read")]
            thread: String,
        },
        #[serde(other)]
        Unknown,
    }
    let old: OldRequest =
        serde_json::from_value(serde_json::to_value(&set_model).unwrap()).unwrap();
    assert!(matches!(old, OldRequest::Unknown));
}

// ---------------------------------------------------------------------------
// Plugin views

#[test]
fn view_requests_round_trip() {
    let mount = ClientMessage {
        id: 1,
        request: Request::MountView {
            view: 3,
            show: "panel:hal.diagrams/fence".into(),
            props: "{}".into(),
            width: 360.0,
            height: 0.0,
            form_factor: FormFactor::Phone,
            project: None,
            thread: None,
            slot: None,
        },
    };
    assert_eq!(
        round_trip(&mount),
        json!({"id": 1, "request": "mount_view", "view": 3, "show": "panel:hal.diagrams/fence",
               "props": "{}", "width": 360.0, "height": 0.0, "form_factor": "phone"})
    );
    let panel = ClientMessage {
        id: 2,
        request: Request::MountView {
            view: 4,
            show: "panel:halicarnassus.tasks/tasks".into(),
            props: String::new(),
            width: 360.0,
            height: 0.0,
            form_factor: FormFactor::Phone,
            project: Some("/Users/me/site".into()),
            thread: Some("t-1".into()),
            slot: None,
        },
    };
    assert_eq!(round_trip(&panel)["project"], json!("/Users/me/site"));
    assert_eq!(round_trip(&panel)["thread"], json!("t-1"));
    let child = ClientMessage {
        id: 2,
        request: Request::MountView {
            view: 5,
            show: "panel:hal.usage/card".into(),
            props: "{\"compact\":true}".into(),
            width: 320.0,
            height: 0.0,
            form_factor: FormFactor::Phone,
            project: None,
            thread: None,
            slot: Some(SlotOf { parent: 4, id: "usage".into() }),
        },
    };
    assert_eq!(round_trip(&child)["slot"], json!({"parent": 4, "id": "usage"}));
    let action = ClientMessage {
        id: 2,
        request: Request::ViewAction { view: 3, rev: 4, action: "copy".into() },
    };
    assert_eq!(
        round_trip(&action),
        json!({"id": 2, "request": "view_action", "view": 3, "rev": 4, "action": "copy"})
    );
    round_trip(&ClientMessage { id: 3, request: Request::UnmountView { view: 3 } });
    round_trip(&ClientMessage {
        id: 4,
        request: Request::ResizeView { view: 3, width: 1.0, height: 2.0 },
    });
    round_trip(&ClientMessage { id: 5, request: Request::Icon { name: "copy".into() } });
    // A newer app's form factor reads as unknown, not a refused request.
    let read: ClientMessage = serde_json::from_value(json!({"id": 6, "request": "mount_view",
        "view": 1, "show": "panel:a/b", "width": 1.0, "form_factor": "watch"}))
    .unwrap();
    assert!(matches!(read.request, Request::MountView { form_factor: FormFactor::Unknown, .. }));
}

#[test]
fn view_events_round_trip() {
    use view::*;
    let mut text = ViewNode::new(NodeKind::Text { content: "Hi".into(), selectable: false });
    text.style = vec![Style::Gap(8.0), Style::Bg(Color::Faded("accent".into(), 0.5)), Style::Mono];
    text.on = vec![Handler { event: EventKind::Click, action: "copy".into() }];
    let mut root = ViewNode::new(NodeKind::Container);
    root.children = vec![0];
    root.id = Some("root".into());
    let event = ServerMessage::Event(Event::View {
        view: 1,
        rev: 2,
        plugin: "hal.diagrams".into(),
        nodes: vec![text, root],
    });
    assert_eq!(
        round_trip(&event),
        json!({"message": "event", "event": "view", "view": 1, "rev": 2, "plugin": "hal.diagrams", "nodes": [
            {"kind": {"t": "text", "v": {"content": "Hi", "selectable": false}},
             "style": [{"t": "gap", "v": 8.0}, {"t": "bg", "v": {"t": "faded", "v": ["accent", 0.5]}},
                       {"t": "mono"}],
             "on": [{"event": "click", "action": "copy"}]},
            {"kind": {"t": "container"}, "id": "root", "children": [0]},
        ]})
    );
    let scene = VectorScene {
        width: 10.0,
        height: 5.0,
        fit: VectorFit::Contain,
        shapes: vec![
            VectorShape::Path(VectorPath {
                start: (0.0, 0.0),
                segments: vec![
                    VectorSegment::LineTo((1.0, 1.0)),
                    VectorSegment::CubicTo(((1.0, 2.0), (3.0, 4.0), (5.0, 5.0))),
                ],
                closed: false,
                arrow: true,
                paint: VectorPaint {
                    fill: None,
                    stroke: Some(Color::Token("current".into())),
                    stroke_width: 2.0,
                    dash: Some((2.0, 1.0)),
                },
            }),
            VectorShape::Hotspot(VectorHotspot {
                x: 0.0,
                y: 0.0,
                w: 2.0,
                h: 2.0,
                radius: 0.0,
                action: "node:A".into(),
                tooltip: String::new(),
            }),
        ],
    };
    round_trip(&ServerMessage::Event(Event::Scene {
        plugin: "hal.diagrams".into(),
        name: "d1".into(),
        version: 3,
        scene: scene.clone(),
    }));
    assert_eq!(
        round_trip(&ServerMessage::Event(Event::ViewGone {
            view: 1,
            reason: "gone".into(),
            not_offered: false,
        })),
        json!({"message": "event", "event": "view_gone", "view": 1, "reason": "gone"})
    );
    assert_eq!(
        round_trip(&ServerMessage::Event(Event::ViewGone {
            view: 1,
            reason: "later".into(),
            not_offered: true,
        }))["not_offered"],
        json!(true)
    );
    round_trip(&ServerMessage::Event(Event::CopyText { text: "x".into(), view: None }));
    let catalog = Catalog {
        fences: vec![FenceClaim {
            language: "mermaid".into(),
            plugin: "hal.diagrams".into(),
            panel: "fence".into(),
        }],
        panels: Vec::new(),
        links: Vec::new(),
        viewers: Vec::new(),
        entries: Vec::new(),
    };
    assert_eq!(catalog.fences[0].reference(), "panel:hal.diagrams/fence");
    assert_eq!(
        round_trip(&ServerMessage::Event(Event::Catalog(catalog))),
        json!({"message": "event", "event": "catalog",
               "fences": [{"language": "mermaid", "plugin": "hal.diagrams", "panel": "fence"}]})
    );
    let panels = Catalog {
        fences: Vec::new(),
        panels: vec![
            PanelOffer {
                plugin: "halicarnassus.tasks".into(),
                panel: "tasks".into(),
                title: "Tasks".into(),
                project: None,
                scope: PanelScope::Project,
                icon: None,
                extension_point: None,
                summary: None,
                order: None,
                threads: None,
            },
            PanelOffer {
                plugin: "site.checks".into(),
                panel: "checks".into(),
                title: "Checks".into(),
                project: Some("/site".into()),
                scope: PanelScope::Project,
                icon: None,
                extension_point: None,
                summary: None,
                order: None,
                threads: None,
            },
        ],
        links: Vec::new(),
        viewers: Vec::new(),
        entries: Vec::new(),
    };
    assert_eq!(panels.panels[0].reference(), "panel:halicarnassus.tasks/tasks");
    assert!(panels.panels[0].serves("/anything"));
    assert!(panels.panels[1].serves("/site") && !panels.panels[1].serves("/other"));
    assert!(panels.panels[1].serves("/site/docs"), "a project inside it");
    let mut both = panels.clone();
    both.fences = vec![FenceClaim {
        language: "mermaid".into(),
        plugin: "hal.diagrams".into(),
        panel: "fence".into(),
    }];
    assert!(
        !both.offers("panel:halicarnassus.tasks/tasks", None, None),
        "a project panel takes one"
    );
    assert!(both.offers("panel:halicarnassus.tasks/tasks", Some("/x"), None));
    assert!(both.offers("panel:site.checks/checks", Some("/site/docs"), None));
    assert!(!both.offers("panel:site.checks/checks", Some("/other"), None));
    assert!(!both.offers("panel:site.checks/checks", None, None));
    assert!(both.offers("panel:hal.diagrams/fence", None, None));
    assert!(
        !both.offers("panel:hal.diagrams/fence", Some("/site"), None),
        "a code block takes none"
    );
    assert!(!both.offers("mermaid:x", None, None), "only the claim's own reference");
    assert!(!both.offers("panel:halicarnassus.tasks/tasks", Some("/x"), Some("t")), "no thread");
    assert!(!both.offers("panel:hal.diagrams/fence", None, Some("t")), "a code block takes none");
    assert!(!panels.panels[1].serves("/site2"), "by whole folder names");
    assert_eq!(
        round_trip(&ServerMessage::Event(Event::Catalog(panels))),
        json!({"message": "event", "event": "catalog", "panels": [
            {"plugin": "halicarnassus.tasks", "panel": "tasks", "title": "Tasks"},
            {"plugin": "site.checks", "panel": "checks", "title": "Checks", "project": "/site"}]})
    );
    round_trip(&ServerMessage::Reply {
        id: 1,
        result: ReplyResult::Ok(Response::Icon { scene: Some(scene) }),
    });
    round_trip(&ServerMessage::Reply {
        id: 1,
        result: ReplyResult::Ok(Response::Icon { scene: None }),
    });
}

#[test]
fn panels_mount_and_list_by_scope() {
    let offer = |plugin: &str, project: Option<&str>, scope| PanelOffer {
        plugin: plugin.into(),
        panel: "p".into(),
        title: plugin.into(),
        project: project.map(Into::into),
        scope,
        icon: None,
        extension_point: None,
        summary: None,
        order: None,
        threads: None,
    };
    let catalog = Catalog {
        fences: Vec::new(),
        panels: vec![
            offer("usage", None, PanelScope::App),
            offer("changes", None, PanelScope::Thread),
            offer("tasks", None, PanelScope::Project),
            offer("site.agents", Some("/site"), PanelScope::Thread),
            offer("site.checks", Some("/site"), PanelScope::Project),
            offer("future", None, PanelScope::Unknown),
        ],
        links: Vec::new(),
        viewers: Vec::new(),
        entries: Vec::new(),
    };
    // App: neither a project nor a thread.
    assert!(catalog.offers("panel:usage/p", None, None));
    assert!(!catalog.offers("panel:usage/p", Some("/x"), None));
    assert!(!catalog.offers("panel:usage/p", None, Some("t")));
    // Thread: a thread, and a project it serves when given or scoped.
    assert!(catalog.offers("panel:changes/p", Some("/x"), Some("t")));
    assert!(catalog.offers("panel:changes/p", None, Some("t")));
    assert!(!catalog.offers("panel:changes/p", Some("/x"), None));
    assert!(catalog.offers("panel:site.agents/p", Some("/site/docs"), Some("t")));
    assert!(!catalog.offers("panel:site.agents/p", Some("/other"), Some("t")));
    assert!(
        !catalog.offers("panel:site.agents/p", None, Some("t")),
        "a scoped one needs its project"
    );
    // One this phone doesn't know goes nowhere.
    assert!(!catalog.offers("panel:future/p", None, None));
    assert!(!catalog.offers("panel:future/p", Some("/x"), Some("t")));
    let names = |it: &mut dyn Iterator<Item = &PanelOffer>| -> Vec<String> {
        it.map(|p| p.plugin.clone()).collect()
    };
    assert_eq!(names(&mut catalog.app_panels()), ["usage"]);
    assert_eq!(names(&mut catalog.conversation_panels("/x")), ["tasks", "changes"]);
    assert_eq!(
        names(&mut catalog.conversation_panels("/site")),
        ["tasks", "site.checks", "changes", "site.agents"],
        "the project's first, then the thread's"
    );
    // Written only when it isn't `project`; a newer Mac's scope reads as unknown.
    let wire = serde_json::to_value(&catalog).unwrap();
    assert_eq!(wire["panels"][0]["scope"], json!("app"));
    assert_eq!(wire["panels"][1]["scope"], json!("thread"));
    assert!(wire["panels"][2].get("scope").is_none());
    let read: PanelOffer = serde_json::from_value(
        json!({"plugin": "a", "panel": "b", "title": "c", "scope": "galaxy"}),
    )
    .unwrap();
    assert_eq!(read.scope, PanelScope::Unknown);
    let old: PanelOffer =
        serde_json::from_value(json!({"plugin": "a", "panel": "b", "title": "c"})).unwrap();
    assert_eq!(old.scope, PanelScope::Project, "an older Mac's");
}

#[test]
fn unknown_view_variants_are_read_not_refused() {
    use view::*;
    // A newer Mac's kinds, styles, colors, events and shapes, with data and
    // without: each reads as its enum's `Unknown`.
    let nodes: Vec<ViewNode> = serde_json::from_value(json!([
        {"kind": {"t": "hologram", "v": {"depth": 3}}, "children": [1],
         "style": [{"t": "blur", "v": 4.0}, {"t": "glow"}, {"t": "w", "v": {"t": "vh", "v": 50}},
                   {"t": "text_color", "v": {"t": "oklch", "v": [1, 2, 3]}},
                   {"t": "items", "v": "spread"}],
         "on": [{"event": "pinch", "action": "z"}]},
        {"kind": {"t": "sparkles"}},
    ]))
    .unwrap();
    assert_eq!(nodes[0].kind, NodeKind::Unknown(Other));
    assert_eq!(nodes[1].kind, NodeKind::Unknown(Other));
    assert_eq!(
        nodes[0].style,
        vec![
            Style::Unknown(Other),
            Style::Unknown(Other),
            Style::W(Length::Unknown(Other)),
            Style::TextColor(Color::Unknown(Other)),
            Style::Items(Align::Unknown),
        ]
    );
    assert_eq!(nodes[0].on[0].event, EventKind::Unknown);
    let scene: VectorScene = serde_json::from_value(json!({
        "width": 1, "height": 1, "fit": "cover",
        "shapes": [{"t": "star", "v": {"points": 5}},
                   {"t": "path", "v": {"start": [0, 0], "segments": [{"t": "arc_to", "v": [1, 2, 3]}],
                                       "paint": {}}}]
    }))
    .unwrap();
    assert_eq!(scene.fit, VectorFit::Unknown);
    assert_eq!(scene.shapes[0], VectorShape::Unknown(Other));
    let VectorShape::Path(path) = &scene.shapes[1] else { panic!("{scene:?}") };
    assert_eq!(path.segments, vec![VectorSegment::Unknown(Other)]);
}

#[test]
fn welcome_catalog_is_optional() {
    let welcome: Welcome = serde_json::from_value(json!({
        "protocol": 2, "host_name": "m", "host_version": "1", "device_id": "d", "mac_id": "0123456789abcdef"
    }))
    .unwrap();
    assert_eq!(welcome.catalog, None);
}

#[test]
fn interactive_view_requests_round_trip() {
    let input = ClientMessage {
        id: 1,
        request: Request::ViewInput {
            view: 2,
            input: "filter".into(),
            text: "bug".into(),
            cursor: 3,
            seq: 4,
            reset: 1,
            event: InputEvent::Submit,
        },
    };
    assert_eq!(
        round_trip(&input),
        json!({"id": 1, "request": "view_input", "view": 2, "input": "filter", "text": "bug",
               "cursor": 3, "seq": 4, "reset": 1, "event": "submit"})
    );
    // The fields after `text` are optional; an unknown event reads as such.
    let bare: ClientMessage = serde_json::from_value(json!({
        "id": 2, "request": "view_input", "view": 2, "input": "i", "text": "", "event": "paste"
    }))
    .unwrap();
    let Request::ViewInput { seq: 0, cursor: 0, event: InputEvent::Unknown, .. } = bare.request
    else {
        panic!("{bare:?}")
    };
    for request in [
        Request::ListRows { view: 1, list: "issues".into(), keys: vec!["a@1".into()] },
        Request::ViewCommand { view: 1, command: "new".into() },
        Request::TerminalScreen { view: 1, process: "sh".into() },
        Request::FileLines { view: 1, file: 3, start: 10, count: 50 },
    ] {
        round_trip(&ClientMessage { id: 3, request });
    }
    for response in [
        Response::TerminalScreen { lines: vec!["$ ls".into()], cols: 80, rows: 24 },
        Response::FileLines {
            start: 0,
            lines: vec!["a".into()],
            total: 9,
            done: false,
            language: None,
        },
    ] {
        round_trip(&ServerMessage::Reply { id: 4, result: ReplyResult::Ok(response) });
    }
}

#[test]
fn interactive_view_events_round_trip() {
    use view::*;
    let row = ListRow { key: "a@1".into(), nodes: vec![ViewNode::new(NodeKind::Container)] };
    for event in [
        Event::ListRows { view: 1, list: "issues".into(), rows: vec![row] },
        Event::ViewCommands {
            view: 1,
            commands: vec![
                ViewCommand {
                    name: "new".into(),
                    title: "New issue".into(),
                    on: None,
                    keys: vec![],
                },
                ViewCommand {
                    name: "done".into(),
                    title: "Show done".into(),
                    on: Some(true),
                    keys: vec![],
                },
            ],
        },
        Event::CapabilityRefused {
            view: Some(1),
            plugin: "p".into(),
            capability: "threads".into(),
            reason: "Allow it on the Mac first.".into(),
        },
        Event::CapabilityRefused {
            view: None,
            plugin: "p".into(),
            capability: "process".into(),
            reason: "m".into(),
        },
        Event::OpenThread { thread: "t-1".into(), view: None },
        Event::OpenUrl { url: "https://example.com/a".into(), browser: false, view: None },
        Event::OpenUrl { url: "https://example.com/b".into(), browser: true, view: None },
        Event::TerminalOutput { view: 1, process: "sh".into() },
    ] {
        round_trip(&ServerMessage::Event(event));
    }
}

#[test]
fn interactive_nodes_are_optional_fields_and_new_kinds() {
    use view::*;
    // An older Mac's input, list and split: no value, no rows, no titles.
    let old: Vec<ViewNode> = serde_json::from_value(json!([
        {"kind": {"t": "text_input", "v": {"id": "i", "placeholder": "", "max_lines": 1}}},
        {"kind": {"t": "list", "v": {"id": "l", "items": ["a"], "follow_tail": false}}},
        {"kind": {"t": "split", "v": {"id": "s", "horizontal": true, "sizes": []}}},
        {"kind": {"t": "slot", "v": {"show": "panel:a/b", "id": "x"}}},
    ]))
    .unwrap();
    assert!(matches!(&old[3].kind, NodeKind::Slot { props: None, .. }));
    assert!(matches!(&old[0].kind, NodeKind::TextInput { value: None, edit: 0, reset: 0, .. }));
    assert!(matches!(&old[1].kind, NodeKind::List { rows: false, .. }));
    assert!(matches!(&old[2].kind, NodeKind::Split { titles, .. } if titles.is_empty()));
    let new = vec![
        ViewNode::new(NodeKind::TextInput {
            id: "i".into(),
            placeholder: "Filter".into(),
            max_lines: 4,
            value: Some("x".into()),
            edit: 2,
            reset: 1,
            intercept: vec![],
        }),
        ViewNode::new(NodeKind::List {
            id: "l".into(),
            items: vec!["a".into()],
            follow_tail: false,
            rows: true,
        }),
        ViewNode::new(NodeKind::Split {
            id: "s".into(),
            horizontal: true,
            sizes: vec![1., 2.],
            titles: vec!["Issues".into(), "Detail".into()],
            min_size: 0.,
        }),
        ViewNode::new(NodeKind::TerminalText { process: "sh".into() }),
        ViewNode::new(NodeKind::FileText { file: 3, line_numbers: true }),
        ViewNode::new(NodeKind::Slot {
            show: "panel:a/b".into(),
            id: "x".into(),
            props: Some(String::new()),
        }),
    ];
    let json = round_trip(&new);
    assert_eq!(json[3]["kind"], json!({"t": "terminal_text", "v": {"process": "sh"}}));
    // Empty props still say the Mac takes slot mounts.
    assert_eq!(json[5]["kind"]["v"]["props"], json!(""));
}

#[test]
fn link_offers_round_trip_and_older_catalogs_have_none() {
    let catalog = Catalog {
        links: vec![LinkOffer {
            pattern: "https://github.com/*/*/pull/*".into(),
            plugin: "hal.github-pr".into(),
            panel: Some("prs".into()),
            origin: LinkOrigin::Builtin,
        }],
        ..Catalog::default()
    };
    let json = serde_json::to_value(&catalog).unwrap();
    assert_eq!(
        json,
        json!({"links": [{"pattern": "https://github.com/*/*/pull/*", "plugin": "hal.github-pr", "panel": "prs", "origin": "builtin"}]})
    );
    assert_eq!(serde_json::from_value::<Catalog>(json).unwrap(), catalog);
    let older: Catalog = serde_json::from_value(json!({"panels": []})).unwrap();
    assert!(older.links.is_empty());
    // A newer origin reads as `Other`; a missing panel as none.
    let newer: LinkOffer = serde_json::from_value(
        json!({"pattern": "https://a.b/c/*", "plugin": "p", "origin": "team"}),
    )
    .unwrap();
    assert_eq!((newer.origin, newer.panel), (LinkOrigin::Other, None));
    // Without `browser`: it follows the link offers.
    let event: Event =
        serde_json::from_value(json!({"event": "open_url", "url": "https://x.y/"})).unwrap();
    assert_eq!(event, Event::OpenUrl { url: "https://x.y/".into(), browser: false, view: None });
}

#[test]
fn links_open_the_panel_the_winning_claim_names() {
    let offer = |pattern: &str, plugin: &str, panel: Option<&str>, origin| LinkOffer {
        pattern: pattern.into(),
        plugin: plugin.into(),
        panel: panel.map(Into::into),
        origin,
    };
    let panel = |plugin: &str, panel: &str, scope| PanelOffer {
        plugin: plugin.into(),
        panel: panel.into(),
        title: "Pull requests".into(),
        project: None,
        scope,
        icon: None,
        extension_point: None,
        summary: None,
        order: None,
        threads: None,
    };
    let pr = "https://github.com/*/*/pull/*";
    let mut catalog = Catalog {
        panels: vec![
            panel("hal.github-pr", "prs", PanelScope::Project),
            panel("hal.github-pr", "thread-pr", PanelScope::Thread),
            panel("hal.issues", "issue", PanelScope::App),
        ],
        links: vec![
            offer(pr, "hal.github-pr", Some("prs"), LinkOrigin::Builtin),
            offer(
                "https://github.com/*/*/issues/*",
                "hal.issues",
                Some("issue"),
                LinkOrigin::Builtin,
            ),
            offer(
                "https://github.com/*/*/commit/*",
                "hal.github-pr",
                Some("thread-pr"),
                LinkOrigin::Builtin,
            ),
            offer("https://github.com/*/*/wiki/*", "hal.wiki", Some("gone"), LinkOrigin::Builtin),
        ],
        ..Catalog::default()
    };
    let opens = |c: &Catalog, url: &str| c.link_panel(url).map(PanelOffer::reference);
    assert_eq!(
        opens(&catalog, "https://GitHub.com/o/r/pull/7/files?w=1").as_deref(),
        Some("panel:hal.github-pr/prs")
    );
    assert_eq!(
        opens(&catalog, "https://github.com/o/r/issues/2").as_deref(),
        Some("panel:hal.issues/issue")
    );
    // A thread panel isn't opened for a link, nor a panel the catalog doesn't offer.
    assert_eq!(opens(&catalog, "https://github.com/o/r/commit/abc"), None);
    assert_eq!(opens(&catalog, "https://github.com/o/r/wiki/Home"), None);
    assert_eq!(opens(&catalog, "https://github.com/o/r"), None);
    // A later project plugin doesn't take it from a built-in; a user's does,
    // and with no phone panel the link goes to the browser.
    catalog.links.push(offer(pr, "repo.pr", Some("prs"), LinkOrigin::Other));
    assert_eq!(catalog.link_for("https://github.com/o/r/pull/7").unwrap().plugin, "hal.github-pr");
    catalog.links.push(offer(pr, "me.pr", None, LinkOrigin::User));
    assert_eq!(catalog.link_for("https://github.com/o/r/pull/7").unwrap().plugin, "me.pr");
    assert_eq!(opens(&catalog, "https://github.com/o/r/pull/7"), None);
}

// ---------------------------------------------------------------------------
// Features: an old peer on either side reads the other as it always did.

/// What an app built before features says in its hello, and what a Mac
/// built before them welcomes with, as they went over the wire.
const OLD_HELLO: &str = r#"{"id":1,"request":"hello","protocol":2,"mode":"full"}"#;
const OLD_WELCOME: &str = r#"{"message":"reply","id":1,"ok":{"response":"welcome","protocol":2,
    "host_name":"Studio","host_version":"0.1.0","device_id":"d1","mac_id":"0123456789abcdef"}}"#;

#[test]
fn an_old_hello_asks_for_nothing_and_an_old_welcome_grants_nothing() {
    let hello: ClientMessage = serde_json::from_str(OLD_HELLO).unwrap();
    let Request::Hello { features, .. } = hello.request else { panic!() };
    assert!(features.is_empty());
    let welcome: ServerMessage = serde_json::from_str(OLD_WELCOME).unwrap();
    let ServerMessage::Reply { result: ReplyResult::Ok(Response::Welcome(welcome)), .. } = welcome
    else {
        panic!()
    };
    assert!(welcome.features.is_empty());
}

#[test]
fn a_new_hello_names_its_features_and_unknown_ones_are_never_granted() {
    let hello = ClientMessage {
        id: 1,
        request: Request::Hello {
            protocol: PROTOCOL,
            mode: Mode::Full,
            device_name: None,
            features: vec![Feature::RichItems, Feature::SeenApart],
        },
    };
    assert_eq!(
        round_trip(&hello),
        json!({"id": 1, "request": "hello", "protocol": 2, "mode": "full",
               "features": ["rich_items", "seen_apart"]})
    );
    // From a newer app: a feature this build doesn't know.
    let newer: ClientMessage = serde_json::from_value(json!({"id": 1, "request": "hello",
        "protocol": 2, "mode": "full", "features": ["seen_apart", "telepathy"]}))
    .unwrap();
    let Request::Hello { features, .. } = newer.request else { panic!() };
    assert_eq!(features, [Feature::SeenApart, Feature::Unknown]);
    assert_eq!(Feature::granted(&features, &Feature::ALL), [Feature::SeenApart]);
    // A client takes only what it asked for, whatever a welcome says.
    assert_eq!(Feature::granted(&[Feature::RichItems], &Feature::ALL), [Feature::RichItems]);
    assert!(Feature::granted(&[], &Feature::ALL).is_empty());
}

#[test]
fn another_computer_says_so_and_older_peers_take_it_for_a_phone() {
    // A computer's hello names it on the wire.
    let hello = ClientMessage {
        id: 1,
        request: Request::Hello {
            protocol: PROTOCOL,
            mode: Mode::Full,
            device_name: None,
            features: Feature::ALL.to_vec(),
        },
    };
    let wire = round_trip(&hello);
    assert_eq!(
        wire["features"],
        json!([
            "rich_items",
            "item_detail",
            "seen_apart",
            "all_alerts",
            "computer",
            "desktop_views",
            "terminal_input",
            "terminal_create",
            "terminal_close",
            "desktop_events",
            "thread_archive",
            "projectless",
            "hal_commands",
            "secret_requests",
            "completion",
            "thread_ops",
            "approvals",
            "projects",
            "documents",
            "threads_listed",
            "mentions",
            "agent_panes",
            "roles"
        ])
    );
    // An older host reads it as a feature it doesn't know, and grants it
    // nothing: it takes the client for a phone, as before.
    let older_host = [Feature::RichItems, Feature::ItemDetail, Feature::SeenApart];
    let asked: Vec<Feature> = serde_json::from_value(json!(["seen_apart", "computer"])).unwrap();
    assert_eq!(asked, [Feature::SeenApart, Feature::Computer]);
    assert_eq!(Feature::granted(&asked, &older_host), [Feature::SeenApart]);
    // A host with it grants it only to a client that says so: a phone's
    // hello (no features, or only alerts) never does.
    assert_eq!(Feature::granted(&asked, &Feature::ALL), [Feature::SeenApart, Feature::Computer]);
    assert!(!Feature::granted(&[Feature::AllAlerts], &Feature::ALL).contains(&Feature::Computer));
    // A newer client's welcome from an older host: no `computer`, so the
    // client knows it's labelled as a phone there.
    let welcome = Feature::granted(&Feature::ALL, &older_host);
    assert!(!welcome.contains(&Feature::Computer));
}

fn tool_item(meta: Option<ItemMeta>) -> Item {
    Item {
        id: 6,
        ix: 1,
        at: None,
        kind: ItemKind::Tool(Tool {
            name: "Bash".into(),
            summary: "cargo test".into(),
            input: r#"{"command":"cargo test"}"#.into(),
            output: None,
            permission: None,
            questions: vec![],
            answers: vec![],
            images: vec![],
            image_captions: vec![],
            documents: vec![],
        }),
        meta: meta.map(Box::new),
    }
}

#[test]
fn item_meta_is_left_out_unless_there_and_an_old_app_reads_past_it() {
    // Without it, an item is byte for byte what it was.
    let plain = serde_json::to_value(tool_item(None)).unwrap();
    assert!(plain.get("meta").is_none());
    let meta = ItemMeta {
        rev: 42,
        label: "cargo test".into(),
        status: ItemStatus::Running,
        tool: Some(ToolMeta { id: "toolu_1".into(), input_bytes: 24, ..ToolMeta::default() }),
        ..ItemMeta::default()
    };
    let rich = round_trip(&tool_item(Some(meta)));
    assert_eq!(
        rich["meta"],
        json!({"rev": 42, "label": "cargo test", "status": "running",
               "tool": {"id": "toolu_1", "input_bytes": 24}})
    );
    // An app that doesn't know `meta` (serde ignores unknown fields) reads
    // the rest as before; a newer status reads as unknown.
    let mut newer = rich.clone();
    newer["meta"]["status"] = json!("pondering");
    let back: Item = serde_json::from_value(newer).unwrap();
    assert_eq!(back.meta.unwrap().status, ItemStatus::Unknown);
    assert_eq!(back.kind, tool_item(None).kind);
}

/// A message's tags go as an object, only when it has some; an item from
/// an older host, without them, reads as having none.
#[test]
fn a_messages_tags_are_left_out_unless_there() {
    let plain = serde_json::to_value(ItemMeta::default()).unwrap();
    assert!(plain.get("tags").is_none());
    let tagged = ItemMeta {
        tags: [("auto-compact".to_owned(), "cache-expiring".to_owned())].into(),
        ..ItemMeta::default()
    };
    let json = round_trip(&tagged);
    assert_eq!(json["tags"], json!({"auto-compact": "cache-expiring"}));
    let older: ItemMeta = serde_json::from_value(json!({"rev": 1, "status": "done"})).unwrap();
    assert!(older.tags.is_empty());
}

#[test]
fn detail_requests_and_chunks_round_trip() {
    let request = ClientMessage {
        id: 9,
        request: Request::ItemDetail(DetailRequest {
            thread: "t".into(),
            item: 6,
            rev: 42,
            part: DetailPart::ToolOutput,
            offset: 0,
        }),
    };
    assert_eq!(
        round_trip(&request),
        json!({"id": 9, "request": "item_detail", "thread": "t", "item": 6, "rev": 42,
               "part": "tool_output", "offset": 0})
    );
    let chunk = DetailChunk {
        item: 6,
        rev: 42,
        part: DetailPart::ToolOutput,
        offset: 3,
        text: "abc".into(),
        total: 6,
        truncated: false,
    };
    assert!(chunk.done());
    assert!(!DetailChunk { offset: 0, ..chunk.clone() }.done());
    let reply =
        ServerMessage::Reply { id: 9, result: ReplyResult::Ok(Response::ItemDetail(chunk)) };
    assert_eq!(round_trip(&reply)["ok"]["response"], "item_detail");
    let seen = ClientMessage { id: 10, request: Request::MarkSeen { thread: "t".into() } };
    assert_eq!(round_trip(&seen), json!({"id": 10, "request": "mark_seen", "thread": "t"}));
    // An old Mac doesn't know them: they read as unknown, and it answers
    // those with an error.
    let old: Request = serde_json::from_value(json!({"request": "telepathy"})).unwrap();
    assert_eq!(old, Request::Unknown);
}

#[test]
fn previews_are_one_short_line() {
    assert_eq!(preview("  Hello\n\n  world  "), "Hello world");
    let long = "word ".repeat(200);
    let cut = preview(&long);
    assert!(cut.len() <= PREVIEW_LIMIT && cut.ends_with('…'));
    let wide = "é".repeat(PREVIEW_LIMIT);
    let cut = preview(&wide);
    assert!(cut.len() <= PREVIEW_LIMIT && cut.ends_with('…'));
}

#[test]
fn worktree_statuses_are_optional_and_tolerate_new_states() {
    let old = json!({
        "id": "t", "project": "/p", "cwd": "/p", "status": "idle",
        "needs_input": false, "unseen": false, "updated_at": 1
    });
    // Missing, or null: unknown.
    let missing: ThreadSummary = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(missing.worktree_status, None);
    let mut null = old.clone();
    null["worktree_status"] = json!(null);
    let null: ThreadSummary = serde_json::from_value(null).unwrap();
    assert_eq!(null.worktree_status, None);
    // Unknown is left out on the way out.
    assert_eq!(round_trip(&plain_summary()), old);
    for (wire, status) in [
        ("fresh", WorktreeStatus::Fresh),
        ("unmerged", WorktreeStatus::Unmerged),
        ("merged", WorktreeStatus::Merged),
        // From a newer host: unknown, not a refused summary.
        ("rebased", WorktreeStatus::Unknown),
    ] {
        let mut summary = old.clone();
        summary["worktree_status"] = json!(wire);
        let read: ThreadSummary = serde_json::from_value(summary.clone()).unwrap();
        assert_eq!(read.worktree_status, Some(status), "{wire}");
        // As an event too, as the first list after the Welcome and every
        // change come.
        let event = round_trip(&ServerMessage::Event(Event::Thread(read.clone())));
        let back: ServerMessage = serde_json::from_value(event).unwrap();
        assert_eq!(back, ServerMessage::Event(Event::Thread(read)), "{wire}");
    }
    let merged = ThreadSummary { worktree_status: Some(WorktreeStatus::Merged), ..plain_summary() };
    assert_eq!(round_trip(&merged)["worktree_status"], "merged");
}

/// The computer catalog of a host that offers Background in its drawer and
/// Files in its pane picker, as the wire has it.
fn computer_catalog() -> Catalog {
    let files = PanelOffer {
        plugin: "hal.files".into(),
        panel: "pane".into(),
        title: "Files".into(),
        project: None,
        scope: PanelScope::Project,
        icon: Some("folder".into()),
        extension_point: None,
        summary: None,
        order: None,
        threads: None,
    };
    let background = PanelOffer {
        plugin: "hal.background".into(),
        panel: "drawer".into(),
        title: "Background".into(),
        project: None,
        scope: PanelScope::Thread,
        icon: Some("layers".into()),
        extension_point: Some("hal.conversation/drawer".into()),
        summary: Some("summary".into()),
        order: Some(10),
        threads: None,
    };
    let tasks = PanelOffer {
        plugin: "halicarnassus.tasks".into(),
        panel: "board".into(),
        title: "Tasks".into(),
        project: Some("/p/hal".into()),
        scope: PanelScope::Project,
        icon: None,
        extension_point: Some("hal.conversation/drawer".into()),
        summary: None,
        order: Some(-5),
        threads: None,
    };
    Catalog {
        fences: vec![],
        panels: vec![files, background, tasks],
        links: vec![],
        viewers: Vec::new(),
        entries: Vec::new(),
    }
}

#[test]
fn a_new_host_offers_desktop_views_only_on_request_and_an_old_phone_reads_it_as_before() {
    // An old phone's hello asks for nothing: a host grants nothing new.
    let phone: Vec<Feature> = serde_json::from_value(json!(["rich_items"])).unwrap();
    assert!(!Feature::granted(&phone, &Feature::ALL).contains(&Feature::DesktopViews));
    // A new host's welcome to that phone: the computer catalog and the new
    // `ViewGone` field are left out, so the phone reads exactly what it did.
    let welcome = Welcome {
        protocol: PROTOCOL,
        host_name: "Mac".into(),
        host_version: "1".into(),
        device_id: "d".into(),
        mac_id: "0123456789abcdef".into(),
        tailnet: None,
        lan_port: None,
        plugins: vec![],
        features: vec![Feature::RichItems],
        catalog: Some(Catalog::default()),
        computer_catalog: None,
        token: None,
    };
    let wire = round_trip(&Response::Welcome(welcome));
    assert!(wire.get("computer_catalog").is_none());
    let gone = Event::ViewGone { view: 3, reason: "x".into(), not_offered: true };
    assert_eq!(
        round_trip(&ServerMessage::Event(gone)),
        json!({"message": "event", "event": "view_gone", "view": 3, "reason": "x",
               "not_offered": true})
    );
    // A phone offer has none of the placement fields on the wire.
    let offer = &computer_catalog().panels[0];
    let wire = serde_json::to_value(offer).unwrap();
    assert!(wire.get("extension_point").is_none() && wire.get("order").is_none());
    // Every event a desktop view may get reads as `Unknown` on an old phone.
    for event in [
        json!({"event": "computer_catalog", "panels": []}),
        json!({"event": "open", "view": 1, "reference": "panel:hal.files/pane"}),
        json!({"event": "view_scroll", "view": 1, "node": "row-3"}),
        json!({"event": "view_focus", "view": 1}),
        json!({"event": "view_keys", "view": 1, "keys": [{"name": "escape"}]}),
        json!({"event": "copy_image", "view": 1, "image": "i1"}),
        json!({"event": "toast", "plugin": "p", "plugin_name": "P", "title": "t"}),
    ] {
        // (These are this build's events: an older one's enum is the same
        // but for them, and `#[serde(other)]` is what it falls back on.)
        let event: Event = serde_json::from_value(event.clone()).unwrap();
        assert_ne!(event, Event::Unknown);
    }
    let unknown: Event =
        serde_json::from_value(json!({"event": "view_teleport", "view": 1})).unwrap();
    assert_eq!(unknown, Event::Unknown);
    // A request an old host doesn't know is `Unknown` there: it answers it
    // with an error, keeping the connection.
    let key: ClientMessage =
        serde_json::from_value(json!({"id": 4, "request": "view_key", "view": 1, "key": "escape"}))
            .unwrap();
    assert_eq!(key.request, Request::ViewKey { view: 1, key: "escape".into() });
}

#[test]
fn a_new_computer_on_an_old_host_gets_no_desktop_views() {
    // An old host doesn't know the feature, so never grants it, and its
    // welcome has no computer catalog: the client keeps its own panels.
    let older_host =
        [Feature::RichItems, Feature::ItemDetail, Feature::SeenApart, Feature::Computer];
    let asked: Vec<Feature> = serde_json::from_value(json!(["computer", "desktop_views"])).unwrap();
    assert_eq!(asked, [Feature::Computer, Feature::DesktopViews]);
    let granted = Feature::granted(&asked, &older_host);
    assert_eq!(granted, [Feature::Computer]);
    // What an older host sends (no `computer_catalog`)
    // reads with them empty.
    let welcome: Response = serde_json::from_value(json!({"response": "welcome",
        "protocol": 2, "host_name": "Old Mac", "host_version": "0.0.9", "device_id": "d",
        "mac_id": "0123456789abcdef", "features": ["computer"], "catalog": {}}))
    .unwrap();
    let Response::Welcome(welcome) = welcome else { panic!() };
    assert_eq!(welcome.computer_catalog, None);
    assert_eq!(welcome.catalog, Some(Catalog::default()));
    let gone: Event = serde_json::from_value(
        json!({"event": "view_gone", "view": 1, "reason": "r", "not_offered": true}),
    )
    .unwrap();
    let Event::ViewGone { not_offered, .. } = gone else { panic!() };
    assert!(not_offered);
    // An older host's offers read with no placement: picker panels.
    let offer: PanelOffer =
        serde_json::from_value(json!({"plugin": "p", "panel": "x", "title": "X"})).unwrap();
    assert_eq!((offer.extension_point, offer.summary, offer.order), (None, None, None));
}

#[test]
fn the_computer_catalog_round_trips_and_places_what_the_host_window_does() {
    let catalog = computer_catalog();
    let wire = round_trip(&ServerMessage::Event(Event::ComputerCatalog(catalog.clone())));
    assert_eq!(wire["event"], "computer_catalog");
    assert_eq!(wire["panels"][1]["extension_point"], "hal.conversation/drawer");
    assert_eq!(wire["panels"][1]["summary"], "summary");
    assert_eq!(wire["panels"][1]["order"], 10);
    // The drawer's extensions by order, then plugin; the picker without them.
    let drawer: Vec<&str> =
        catalog.extensions_at("hal.conversation/drawer").iter().map(|p| p.title.as_str()).collect();
    assert_eq!(drawer, ["Tasks", "Background"]);
    let picker: Vec<&str> = catalog.picker_panels().map(|p| p.title.as_str()).collect();
    assert_eq!(picker, ["Files"]);
    // Desktop mounts: any context, a scoped plugin's only in its project,
    // an extension's summary as its own panel, nothing else.
    assert!(catalog.offers_desktop("panel:hal.files/pane", None));
    assert!(catalog.offers_desktop("panel:hal.files/pane", Some("/p/other")));
    assert!(catalog.offers_desktop("panel:hal.background/drawer", Some("/p/hal")));
    assert!(catalog.offers_desktop("panel:hal.background/summary", Some("/p/hal")));
    assert!(catalog.offers_desktop("panel:halicarnassus.tasks/board", Some("/p/hal/sub")));
    assert!(!catalog.offers_desktop("panel:halicarnassus.tasks/board", Some("/p/other")));
    assert!(!catalog.offers_desktop("panel:halicarnassus.tasks/board", None));
    assert!(!catalog.offers_desktop("panel:hal.background/other", None));
    assert!(!catalog.offers_desktop("file:/etc/passwd", None));
    assert_eq!(
        catalog.desktop_offer("panel:hal.background/summary", None).map(|(o, p)| (&*o.title, p)),
        Some(("Background", "summary"))
    );
}

#[test]
fn desktop_view_events_round_trip() {
    let events = [
        Event::Open {
            view: 2,
            reference: "panel:hal.files/pane".into(),
            tab: true,
            props: "{}".into(),
            instead: false,
        },
        Event::Open {
            view: 2,
            reference: "file:/p/a.rs".into(),
            tab: false,
            props: String::new(),
            instead: false,
        },
        Event::Open {
            view: 2,
            reference: "hal.usage:thread".into(),
            tab: false,
            props: String::new(),
            instead: true,
        },
        Event::ViewScroll { view: 2, node: "list".into(), child: Some(4) },
        Event::ViewScroll { view: 2, node: "row-1".into(), child: None },
        Event::FileViewScroll { view: 2, file: 3, line: 9_000_000_000, reveal: false },
        Event::FileViewScroll { view: 2, file: 3, line: 41, reveal: true },
        Event::ViewFocus { view: 2, input: Some("search".into()) },
        Event::ViewFocus { view: 2, input: None },
        Event::ViewKeys {
            view: 2,
            keys: vec![
                KeyOffer { name: "escape".into(), defaults: vec!["escape".into()] },
                KeyOffer { name: "stop".into(), defaults: vec!["shift-s".into(), "x".into()] },
            ],
        },
        Event::CopyImage { view: 2, image: ImageRef("img-1".into()) },
        Event::Toast {
            view: Some(2),
            plugin: "hal.background".into(),
            plugin_name: "Background".into(),
            key: "k".into(),
            level: ToastLevel::Warning,
            title: "Stopped".into(),
            body: Some("npm run dev".into()),
        },
    ];
    for event in events {
        round_trip(&ServerMessage::Event(event));
    }
    assert_eq!(
        round_trip(&ServerMessage::Event(Event::ViewFocus { view: 1, input: None })),
        json!({"message": "event", "event": "view_focus", "view": 1})
    );
    // `instead` goes only when set; an older server's Open reads as not.
    let open = |instead| Event::Open {
        view: 2,
        reference: "hal.usage:thread".into(),
        tab: false,
        props: String::new(),
        instead,
    };
    assert_eq!(
        round_trip(&ServerMessage::Event(open(true))),
        json!({"message": "event", "event": "open", "view": 2,
            "reference": "hal.usage:thread", "instead": true})
    );
    assert_eq!(
        round_trip(&ServerMessage::Event(open(false))),
        json!({"message": "event", "event": "open", "view": 2, "reference": "hal.usage:thread"})
    );
    let toast: Event = serde_json::from_value(json!({"event": "toast", "plugin": "p",
        "plugin_name": "P", "title": "t", "level": "catastrophic"}))
    .unwrap();
    let Event::Toast { level, .. } = toast else { panic!() };
    assert_eq!(level, ToastLevel::Unknown);
    round_trip(&ClientMessage { id: 9, request: Request::ViewKey { view: 1, key: "e".into() } });
    assert_eq!(
        round_trip(&ClientMessage { id: 10, request: Request::FocusView { view: Some(2) } }),
        json!({"id": 10, "request": "focus_view", "view": 2})
    );
    assert_eq!(
        round_trip(&ClientMessage { id: 11, request: Request::FocusView { view: None } }),
        json!({"id": 11, "request": "focus_view"})
    );
    let mut bindings = std::collections::BTreeMap::new();
    bindings.insert("mention".into(), vec!["g".into()]);
    bindings.insert("copy".into(), vec![]);
    assert_eq!(
        round_trip(&ClientMessage {
            id: 12,
            request: Request::ViewKeybindings { view: 2, keys: bindings },
        }),
        json!({"id": 12, "request": "view_keybindings", "view": 2, "keys": {"copy": [], "mention": ["g"]}})
    );
    assert_eq!(
        round_trip(&ClientMessage {
            id: 13,
            request: Request::ViewKeybindings { view: 2, keys: std::collections::BTreeMap::new() },
        }),
        json!({"id": 13, "request": "view_keybindings", "view": 2})
    );
}

#[test]
fn a_file_view_scroll_is_skipped_by_an_older_client() {
    let event =
        ServerMessage::Event(Event::FileViewScroll { view: 2, file: 3, line: 41, reveal: true });
    let wire = serde_json::to_value(&event).unwrap();
    assert_eq!(
        wire,
        json!({"message": "event", "event": "file_view_scroll", "view": 2, "file": 3, "line": 41,
            "reveal": true})
    );
    // A go to line leaves `reveal` out, and reads back without it.
    let plain = Event::FileViewScroll { view: 2, file: 3, line: 41, reveal: false };
    let wire_plain = serde_json::to_value(ServerMessage::Event(plain.clone())).unwrap();
    assert!(wire_plain.get("reveal").is_none());
    assert_eq!(
        serde_json::from_value::<ServerMessage>(wire_plain).unwrap(),
        ServerMessage::Event(plain)
    );
    // A client from before it: skipped, not refused.
    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(tag = "event", rename_all = "snake_case")]
    enum Older {
        ViewScroll {
            view: u64,
            node: String,
        },
        #[serde(other)]
        Unknown,
    }
    assert_eq!(serde_json::from_value::<Older>(wire).unwrap(), Older::Unknown);
}

#[test]
fn cursor_styles_round_trip_and_an_unknown_one_reads_as_such() {
    use view::{CursorStyle as C, Style};
    let all = [
        (C::Arrow, "arrow"),
        (C::Pointer, "pointer"),
        (C::Text, "text"),
        (C::ResizeCol, "resize_col"),
        (C::ResizeRow, "resize_row"),
    ];
    for (cursor, name) in all {
        let node = ViewNode {
            style: vec![Style::Cursor(cursor)],
            hover: vec![Style::Cursor(cursor)],
            ..ViewNode::new(view::NodeKind::Container)
        };
        let wire = round_trip(&node);
        assert_eq!(wire["style"], json!([{"t": "cursor", "v": name}]));
        assert_eq!(wire["hover"], json!([{"t": "cursor", "v": name}]));
    }
    // A newer Mac's cursor reads as unknown, not a refused tree.
    let newer: Style = serde_json::from_value(json!({"t": "cursor", "v": "grab"})).unwrap();
    assert_eq!(newer, Style::Cursor(C::Unknown));
    // An older app, which has no cursor style, skips the whole style.
    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(tag = "t", content = "v", rename_all = "snake_case")]
    enum Older {
        Underline,
        #[serde(untagged)]
        Unknown(view::Other),
    }
    let old: Vec<Older> =
        serde_json::from_value(json!([{"t": "cursor", "v": "pointer"}, {"t": "underline"}]))
            .unwrap();
    assert_eq!(old, [Older::Unknown(view::Other), Older::Underline]);
}

#[test]
fn hover_styles_and_default_keys_are_left_out_when_empty() {
    // A phone's tree and commands read exactly as before.
    let node = ViewNode::new(view::NodeKind::Container);
    assert_eq!(serde_json::to_value(&node).unwrap(), json!({"kind": {"t": "container"}}));
    let command = ViewCommand { name: "n".into(), title: "N".into(), on: None, keys: vec![] };
    assert_eq!(serde_json::to_value(&command).unwrap(), json!({"name": "n", "title": "N"}));
    // A desktop view's carry them.
    let hovered = ViewNode { hover: vec![view::Style::Opacity(0.5)], ..node };
    let wire = round_trip(&hovered);
    assert_eq!(wire["hover"], json!([{"t": "opacity", "v": 0.5}]));
    let keyed = ViewCommand { keys: vec!["cmd-shift-n".into()], ..command };
    assert_eq!(round_trip(&keyed)["keys"], json!(["cmd-shift-n"]));
    // From an older host: none.
    let old: ViewNode = serde_json::from_value(json!({"kind": {"t": "spinner"}})).unwrap();
    assert!(old.hover.is_empty());
}

#[test]
fn a_phones_copy_and_opens_read_as_before_and_a_desktop_views_name_it() {
    // A phone's: byte for byte what it always was.
    let copy = Event::CopyText { text: "x".into(), view: None };
    assert_eq!(
        serde_json::to_string(&ServerMessage::Event(copy)).unwrap(),
        r#"{"message":"event","event":"copy_text","text":"x"}"#
    );
    let open = Event::OpenThread { thread: "t".into(), view: None };
    assert_eq!(round_trip(&ServerMessage::Event(open)).get("view"), None);
    let url = Event::OpenUrl { url: "https://a.b/".into(), browser: true, view: None };
    assert_eq!(round_trip(&ServerMessage::Event(url)).get("view"), None);
    // A desktop view's carry it.
    let copy = Event::CopyText { text: "x".into(), view: Some(3) };
    assert_eq!(round_trip(&ServerMessage::Event(copy))["view"], 3);
    let url = Event::OpenUrl { url: "https://a.b/".into(), browser: false, view: Some(3) };
    assert_eq!(round_trip(&ServerMessage::Event(url))["view"], 3);
}

/// A computer catalog's published entries (`Catalog::entries`) go only to a
/// computer: a phone's catalog, which never has any, is the same bytes as
/// before they existed, and a project plugin's entries list only in its
/// project.
#[test]
fn published_entries_are_a_computers_and_a_phones_catalog_is_unchanged() {
    let phone = Catalog {
        fences: vec![FenceClaim {
            language: "mermaid".into(),
            plugin: "hal.diagrams".into(),
            panel: "fence".into(),
        }],
        panels: computer_catalog().panels[..1].to_vec(),
        links: Vec::new(),
        viewers: Vec::new(),
        entries: Vec::new(),
    };
    assert_eq!(
        serde_json::to_string(&ServerMessage::Event(Event::Catalog(phone))).unwrap(),
        concat!(
            r#"{"message":"event","event":"catalog","fences":[{"language":"mermaid","#,
            r#""plugin":"hal.diagrams","panel":"fence"}],"panels":[{"plugin":"hal.files","#,
            r#""panel":"pane","title":"Files","icon":"folder"}]}"#
        )
    );
    let entry = |reference: &str, project: Option<&str>| EntryOffer {
        plugin: "hal.changes".into(),
        reference: reference.into(),
        title: "Changes".into(),
        icon: Some("diff".into()),
        detail: None,
        keywords: Vec::new(),
        project: project.map(Into::into),
    };
    let mut computer = computer_catalog();
    computer.entries = vec![entry("hal.changes.pane:new", None), entry("site.x:a", Some("/site"))];
    let wire = round_trip(&ServerMessage::Event(Event::ComputerCatalog(computer.clone())));
    assert_eq!(
        wire["entries"][0],
        json!({"plugin": "hal.changes", "reference": "hal.changes.pane:new", "title": "Changes",
               "icon": "diff"})
    );
    let listed = |project| -> Vec<&str> {
        computer.entries_for(project).map(|e| e.reference.as_str()).collect()
    };
    assert_eq!(listed(None), ["hal.changes.pane:new"]);
    assert_eq!(listed(Some("/site/docs")), ["hal.changes.pane:new", "site.x:a"]);
    assert_eq!(listed(Some("/other")), ["hal.changes.pane:new"]);
    assert!(computer.offers_entry("hal.changes.pane:new", None));
    assert!(computer.offers_entry("site.x:a", Some("/site/docs")));
    assert!(!computer.offers_entry("site.x:a", Some("/site-other")));
    assert!(!computer.offers_entry("site.x:a", None));
    assert!(!computer.offers_entry("site.x:new", Some("/site")));
}

#[test]
fn launchers_have_new_as_the_full_reference_id() {
    assert!(view::is_launcher("hal.changes:new"));
    assert!(!view::is_launcher("file:/new"));
    assert!(!view::is_launcher("new"));
    assert!(!view::is_launcher("panel:hal.files/pane"));
}

#[test]
fn desktop_viewer_titles_round_trip_and_remain_optional() {
    #[derive(Deserialize)]
    struct OlderCatalog {
        panels: Vec<PanelOffer>,
    }

    let older = computer_catalog();
    let wire = serde_json::to_value(&older).unwrap();
    assert!(wire.get("viewers").is_none());
    assert!(serde_json::from_value::<Catalog>(wire).unwrap().viewers.is_empty());

    let mut current = older.clone();
    current.viewers.push(ViewerOffer {
        kind: "example.checks.result".into(),
        panel: "example.checks/results".into(),
        title: "Check results".into(),
        project: Some("/example/repo".into()),
    });
    let wire = round_trip(&ServerMessage::Event(Event::ComputerCatalog(current.clone())));
    assert_eq!(wire["viewers"][0]["title"], "Check results");
    assert_eq!(serde_json::from_value::<Catalog>(wire.clone()).unwrap(), current);
    assert_eq!(serde_json::from_value::<OlderCatalog>(wire).unwrap().panels, older.panels);
}

// ---------------------------------------------------------------------------
// Interactive terminals

#[test]
fn terminal_requests_round_trip() {
    let requests = [
        (
            Request::TerminalCreate {
                create: "ab12".into(),
                project: Some("/p".into()),
                thread: None,
                boot: None,
            },
            json!({"id": 1, "request": "terminal_create", "create": "ab12", "project": "/p"}),
        ),
        (
            Request::TerminalAttach { view: 3, process: "term-1".into() },
            json!({"id": 1, "request": "terminal_attach", "view": 3, "process": "term-1"}),
        ),
        (
            Request::TerminalDetach { handle: 9 },
            json!({"id": 1, "request": "terminal_detach", "handle": 9}),
        ),
        (
            Request::TerminalAck { handle: 9, rev: 4 },
            json!({"id": 1, "request": "terminal_ack", "handle": 9, "rev": 4}),
        ),
        (
            Request::TerminalSize {
                handle: 9,
                seq: 2,
                rows: 40,
                cols: 120,
                cell_w: 7.5,
                cell_h: 16.,
                claim: true,
            },
            json!({"id": 1, "request": "terminal_size", "handle": 9, "seq": 2, "rows": 40,
                   "cols": 120, "cell_w": 7.5, "cell_h": 16.0, "claim": true}),
        ),
        (
            Request::TerminalKey {
                handle: 9,
                key: "up".into(),
                modifiers: term::Modifiers { control: true, ..Default::default() },
            },
            json!({"id": 1, "request": "terminal_key", "handle": 9, "key": "up",
                   "modifiers": {"control": true}}),
        ),
        (
            Request::TerminalText { handle: 9, text: "日本".into() },
            json!({"id": 1, "request": "terminal_text", "handle": 9, "text": "日本"}),
        ),
        (
            Request::TerminalPaste { handle: 9, paste: 1, part: 0, last: true, text: "ls".into() },
            json!({"id": 1, "request": "terminal_paste", "handle": 9, "paste": 1, "part": 0,
                   "last": true, "text": "ls"}),
        ),
        (
            Request::TerminalMouse {
                handle: 9,
                size_seq: 3,
                kind: term::MouseKind::Down,
                button: term::MouseButton::Right,
                row: 1,
                col: 2,
                modifiers: term::Modifiers::default(),
            },
            json!({"id": 1, "request": "terminal_mouse", "handle": 9, "size_seq": 3,
                   "kind": "down", "button": "right", "row": 1, "col": 2, "modifiers": {}}),
        ),
    ];
    for (request, wire) in requests {
        assert_eq!(round_trip(&ClientMessage { id: 1, request }), wire);
    }
    let created = ServerMessage::Reply {
        id: 1,
        result: ReplyResult::Ok(Response::TerminalCreated { reference: "terminal:term-3".into() }),
    };
    assert_eq!(
        round_trip(&created),
        json!({"message": "reply", "id": 1,
               "ok": {"response": "terminal_created", "reference": "terminal:term-3"}})
    );
    let attached = ServerMessage::Reply {
        id: 2,
        result: ReplyResult::Ok(Response::TerminalAttached { handle: 7 }),
    };
    assert_eq!(
        round_trip(&attached),
        json!({"message": "reply", "id": 2,
               "ok": {"response": "terminal_attached", "handle": 7}})
    );
}

#[test]
fn terminal_close_round_trips() {
    let close = Request::TerminalClose { process: "term-4".into() };
    assert_eq!(
        round_trip(&ClientMessage { id: 1, request: close }),
        json!({"id": 1, "request": "terminal_close", "process": "term-4"})
    );
    let cases = [
        (term::CloseOutcome::Closed, json!({"response": "terminal_closed", "outcome": "closed"})),
        (term::CloseOutcome::Kept, json!({"response": "terminal_closed", "outcome": "kept"})),
    ];
    for (outcome, ok) in cases {
        let reply = ServerMessage::Reply {
            id: 4,
            result: ReplyResult::Ok(Response::TerminalClosed { outcome }),
        };
        assert_eq!(round_trip(&reply), json!({"message": "reply", "id": 4, "ok": ok}));
    }
}

#[test]
fn terminal_close_is_compatible_both_ways() {
    // An older client reads the response it never knew as Unknown.
    #[derive(Deserialize, Debug, PartialEq)]
    #[serde(tag = "response", rename_all = "snake_case")]
    enum OlderResponse {
        TerminalAttached {
            handle: u64,
        },
        #[serde(other)]
        Unknown,
    }
    let closed =
        serde_json::to_value(Response::TerminalClosed { outcome: term::CloseOutcome::Closed })
            .unwrap();
    assert_eq!(serde_json::from_value::<OlderResponse>(closed).unwrap(), OlderResponse::Unknown);
    // An older host reads the close request as Unknown, which it answers
    // with an error and keeps the connection.
    let request: ClientMessage =
        serde_json::from_value(json!({"id": 1, "request": "terminal_close_ish", "process": "x"}))
            .unwrap();
    assert_eq!(request.request, Request::Unknown);
    // A newer outcome reads as Unknown here: unconfirmed.
    let newer: Response =
        serde_json::from_value(json!({"response": "terminal_closed", "outcome": "vaporized"}))
            .unwrap();
    assert_eq!(newer, Response::TerminalClosed { outcome: term::CloseOutcome::Unknown });
    // An older host knows nothing of the feature: never granted.
    let old_host = [Feature::DesktopViews, Feature::TerminalInput, Feature::TerminalCreate];
    assert!(!Feature::granted(&Feature::ALL, &old_host).contains(&Feature::TerminalClose));
    // An unknown feature name from a newer peer is Unknown, never granted.
    let f: Feature = serde_json::from_value(json!("terminal_teleport")).unwrap();
    assert_eq!(f, Feature::Unknown);
}

fn sample_frame() -> term::TermFrame {
    use term::*;
    TermFrame {
        handle: 7,
        rev: 2,
        base: Some(1),
        part: 0,
        parts: 1,
        meta: Some(FrameMeta {
            rows: 2,
            cols: 4,
            size_seq: 1,
            modes: mode::BRACKETED_PASTE | mode::SHOW_CURSOR,
            cursor: Cursor { row: 1, col: 2, visible: true, shape: CursorShape::Beam },
            palette: vec![
                PaletteChange { index: 257, rgb: Some([1, 2, 3]) },
                PaletteChange { index: 4, rgb: None },
            ],
            history_epoch: 1,
            history_end: 30,
            gap: Some(Gap { from: 10, to: 20 }),
            history_retract: Some(25),
            uncertain: false,
            exit: Some(ExitStatus::Exited { code: 2 }),
        }),
        styles: vec![
            Style::plain(),
            Style {
                fg: TermColor::Indexed(196),
                bg: TermColor::Rgb([0, 0, 0]),
                underline: Some(TermColor::Named(1)),
                flags: flags::BOLD | flags::WIDE,
            },
        ],
        links: vec!["https://example.com".into()],
        rows: vec![TermRow {
            line: 1,
            wrapped: true,
            text: "a漢 b".into(),
            styles: vec![(0, 0), (1, 1)],
            extras: vec![(3, "\u{301}".into())],
            links: vec![(0, 1, 0)],
        }],
        history: vec![TermRow { line: 29, text: "$ ls".into(), ..TermRow::default() }],
    }
}

#[test]
fn terminal_events_round_trip_and_older_peers_skip_them() {
    let frame =
        ServerMessage::Event(Event::TerminalFrame(term::TermFramePart::encode(&sample_frame())));
    let wire = round_trip(&frame);
    assert_eq!(wire["event"], "terminal_frame");
    // The part travels as text, decoded only once its size is known.
    let part: serde_json::Value = serde_json::from_str(wire["part"].as_str().unwrap()).unwrap();
    assert_eq!(part["styles"][0], json!({}), "the default style is empty");
    assert_eq!(part["meta"]["exit"], json!({"status": "exited", "code": 2}));
    let ServerMessage::Event(Event::TerminalFrame(wrapped)) = frame else { unreachable!() };
    assert_eq!(wrapped.decode(), Some(sample_frame()));
    // Another handle's inside: broken.
    let lying = term::TermFramePart { handle: 1, ..wrapped.clone() };
    assert_eq!(lying.decode(), None);
    let gone =
        ServerMessage::Event(Event::TerminalGone { handle: 7, reason: term::GoneReason::NotShown });
    assert_eq!(
        round_trip(&gone),
        json!({"message": "event", "event": "terminal_gone", "handle": 7, "reason": "not_shown"})
    );
    // An older peer's Event has neither: it reads them as Unknown. A newer
    // reason or exit status reads as Unknown here.
    let newer: Event = serde_json::from_value(
        json!({"event": "terminal_gone", "handle": 7, "reason": "eaten_by_a_grue"}),
    )
    .unwrap();
    assert_eq!(newer, Event::TerminalGone { handle: 7, reason: term::GoneReason::Unknown });
    let status: term::ExitStatus = serde_json::from_value(json!({"status": "vanished"})).unwrap();
    assert_eq!(status, term::ExitStatus::Unknown);
    let unknown: Event =
        serde_json::from_value(json!({"event": "terminal_hologram", "handle": 7})).unwrap();
    assert_eq!(unknown, Event::Unknown);
}

#[test]
fn terminal_features_need_desktop_views_even_when_a_phone_asks_for_everything() {
    // A phone asking for every feature: the host takes away DesktopViews,
    // and the terminal features go with it.
    let mut features = Feature::granted(&Feature::ALL, &Feature::ALL);
    assert!(features.contains(&Feature::TerminalCreate));
    features.retain(|f| *f != Feature::DesktopViews);
    Feature::prune(&mut features);
    assert!(!features.contains(&Feature::TerminalInput));
    assert!(!features.contains(&Feature::TerminalCreate));
    assert!(features.contains(&Feature::RichItems));
    // Asking for create alone, or create without input, grants nothing new.
    assert!(Feature::granted(&[Feature::TerminalCreate], &Feature::ALL).is_empty());
    assert_eq!(
        Feature::granted(&[Feature::DesktopViews, Feature::TerminalCreate], &Feature::ALL),
        [Feature::DesktopViews]
    );
    // Close needs input too, and goes with it.
    assert!(
        Feature::granted(&[Feature::DesktopViews, Feature::TerminalClose], &Feature::ALL)
            == [Feature::DesktopViews]
    );
    let mut close = Feature::granted(
        &[Feature::DesktopViews, Feature::TerminalInput, Feature::TerminalClose],
        &Feature::ALL,
    );
    assert!(close.contains(&Feature::TerminalClose));
    close.retain(|f| *f != Feature::DesktopViews);
    Feature::prune(&mut close);
    assert!(close.is_empty());
    // An older host knows neither.
    let old = [Feature::RichItems, Feature::DesktopViews];
    assert_eq!(Feature::granted(&Feature::ALL, &old), old);
}

/// The biggest part a host may send ([`term::MAX_PART`] of JSON, a long
/// row of text), with the largest ids, as a whole message.
pub(crate) fn largest_part_message() -> Vec<u8> {
    let mut frame = term::TermFrame {
        handle: u64::MAX,
        rev: u64::MAX,
        base: Some(u64::MAX),
        part: u32::MAX,
        parts: u32::MAX,
        rows: vec![term::TermRow { line: u64::MAX, text: String::new(), ..Default::default() }],
        ..Default::default()
    };
    let base = serde_json::to_vec(&frame).unwrap().len();
    frame.rows[0].text = "x".repeat(term::MAX_PART - base);
    assert_eq!(serde_json::to_vec(&frame).unwrap().len(), term::MAX_PART);
    let wrapped = term::TermFramePart::encode(&frame);
    assert!(wrapped.decode().is_some(), "the largest part decodes");
    serde_json::to_vec(&ServerMessage::Event(Event::TerminalFrame(wrapped))).unwrap()
}

/// A part past what a host may send isn't decoded at all: its rows,
/// styles and links never expand into memory.
#[test]
fn an_oversized_part_is_refused_before_it_is_decoded() {
    // Short entries that would expand many times over in typed vectors.
    let styles = vec!["{}"; (term::MAX_PART + term::PART_SLACK) / 3 + 1].join(",");
    let part = format!(r#"{{"handle":1,"rev":1,"parts":1,"styles":[{styles}]}}"#);
    assert!(part.len() > term::MAX_PART + term::PART_SLACK);
    let message =
        serde_json::to_vec(&ServerMessage::Event(Event::TerminalFrame(term::TermFramePart {
            handle: 1,
            part,
        })))
        .unwrap();
    // As a client reads a message off its channel.
    let ServerMessage::Event(Event::TerminalFrame(wrapped)) =
        serde_json::from_slice::<ServerMessage>(&message).unwrap()
    else {
        panic!("a frame part");
    };
    assert_eq!(wrapped.decode(), None);
}

#[test]
fn the_largest_terminal_part_fits_one_sealed_frame() {
    assert!(largest_part_message().len() <= 65_518);
}

#[test]
fn lines_go_through_a_parts_tables_and_back() {
    use term::*;
    let red = Style { fg: TermColor::Indexed(1), ..Style::plain() };
    let mut line = Line::blank(6);
    line.text = "ab漢 cd".into();
    line.push_style(0, Style::plain());
    line.push_style(1, red);
    line.push_style(2, red);
    line.push_style(4, Style::plain());
    line.links.push((4, 6, "https://example.com/".into()));
    line.extras.push((0, "\u{301}".into()));
    assert_eq!(line.styles, [(1, red), (4, Style::plain())], "runs stay normal");
    assert_eq!(line.style_at(0), Style::plain());
    assert_eq!(line.style_at(3), red);
    assert_eq!(line.style_at(5), Style::plain());
    let mut tables = Tables::default();
    let row = line.to_wire(4, &mut tables);
    let again = Line { wrapped: true, ..line.clone() }.to_wire(5, &mut tables);
    assert_eq!(tables.styles.len(), 2, "shared within the part");
    assert_eq!(tables.links.len(), 1);
    assert_eq!(Line::from_wire(&row, &tables.styles, &tables.links), Some(line.clone()));
    assert!(Line::from_wire(&again, &tables.styles, &tables.links).unwrap().wrapped);
    assert_eq!(Line::from_wire(&row, &[], &tables.links), None, "an unknown style");
}

#[test]
fn fidelity_requests_round_trip() {
    for (request, tag) in [
        (Request::ViewHover { view: 1, action: "row".into(), hovered: true }, "view_hover"),
        (Request::ViewSlide { view: 1, slider: "idle".into(), stop: 3 }, "view_slide"),
        (Request::ViewSplit { view: 1, split: "s".into(), sizes: vec![0.25, 0.75] }, "view_split"),
        (
            Request::ViewInputKey {
                view: 2,
                input: "filter".into(),
                key: "enter".into(),
                text: "ab".into(),
                cursor: 2,
                seq: 4,
                reset: 1,
            },
            "view_input_key",
        ),
    ] {
        assert_eq!(round_trip(&ClientMessage { id: 1, request })["request"], tag);
    }
    for edge in [
        DropEdge::Center,
        DropEdge::Left,
        DropEdge::Right,
        DropEdge::Top,
        DropEdge::Bottom,
        DropEdge::Unknown,
    ] {
        for reference in [false, true] {
            let request = Request::ViewDrop {
                view: 1,
                target: "target".into(),
                from: 2,
                payload: "row".into(),
                edge,
                reference,
            };
            let wire = round_trip(&ClientMessage { id: 1, request });
            assert_eq!(wire["request"], "view_drop");
            assert_eq!(wire.get("reference"), reference.then_some(&serde_json::Value::Bool(true)));
        }
    }
    let behaviours = Behaviours {
        sliders: vec![SliderOffer { prefix: "idle".into(), stops: 8 }],
        list_drops: vec![ListDropOffer { prefix: "tabs".into(), horizontal: true }],
    };
    assert_eq!(
        round_trip(&Event::ViewBehaviours { view: 1, behaviours })["event"],
        "view_behaviours"
    );
}

#[test]
fn fidelity_fields_are_optional_both_ways() {
    use view::NodeKind;
    let input: NodeKind = serde_json::from_value(json!({"t": "text_input", "v": {
        "id": "i", "placeholder": "", "max_lines": 1
    }}))
    .unwrap();
    assert!(matches!(&input, NodeKind::TextInput { intercept, .. } if intercept.is_empty()));
    assert!(round_trip(&input)["v"].get("intercept").is_none());
    let split: NodeKind = serde_json::from_value(json!({"t": "split", "v": {
        "id": "s", "horizontal": true, "sizes": [1, 2]
    }}))
    .unwrap();
    assert!(matches!(&split, NodeKind::Split { min_size: 0., .. }));
    assert!(round_trip(&split)["v"].get("min_size").is_none());

    let mut wire = json!({"id": 1, "request": "view_drop", "view": 1, "from": 2, "payload": "row", "target": "here"});
    let parsed: ClientMessage = serde_json::from_value(wire.clone()).unwrap();
    assert!(matches!(
        parsed.request,
        Request::ViewDrop { edge: DropEdge::Center, reference: false, .. }
    ));
    wire["edge"] = json!("diagonal");
    let parsed: ClientMessage = serde_json::from_value(wire).unwrap();
    assert!(matches!(parsed.request, Request::ViewDrop { edge: DropEdge::Unknown, .. }));
}

#[test]
fn desktop_events_is_granted_only_by_a_peer_that_knows_it() {
    assert!(Feature::granted(&[Feature::DesktopEvents], &Feature::ALL[..6]).is_empty());
    assert!(Feature::granted(&Feature::ALL, &Feature::ALL).contains(&Feature::DesktopEvents));
    assert_eq!(round_trip(&Feature::DesktopEvents), json!("desktop_events"));
}

#[test]
fn the_archive_is_asked_for_and_older_peers_read_it_as_before() {
    // Granted on its own: a phone may have it.
    assert_eq!(
        Feature::granted(&[Feature::ThreadArchive], &Feature::ALL),
        [Feature::ThreadArchive]
    );
    // An older host doesn't know it: nothing granted, so the client keeps
    // to the plain list.
    let asked: Vec<Feature> = serde_json::from_value(json!(["thread_archive"])).unwrap();
    let older_host = &Feature::ALL[..9];
    assert!(Feature::granted(&asked, older_host).is_empty());
    let older: Vec<Feature> = serde_json::from_value(json!(["thread_archive"])).unwrap();
    assert_eq!(older, [Feature::ThreadArchive]);

    // An older client's list request still reads, and still goes out as
    // it did.
    let legacy: Request =
        serde_json::from_value(json!({"request": "archived", "query": "x"})).unwrap();
    assert_eq!(
        legacy,
        Request::Archived {
            query: Some("x".into()),
            project: None,
            limit: None,
            offset: None,
            families: false,
            under: None,
        }
    );
    assert_eq!(round_trip(&legacy), json!({"request": "archived", "query": "x"}));
    let paged = Request::Archived {
        query: None,
        project: Some("/p".into()),
        limit: Some(50),
        offset: Some(100),
        families: false,
        under: None,
    };
    assert_eq!(
        round_trip(&paged),
        json!({"request": "archived", "project": "/p", "limit": 50, "offset": 100})
    );
    // An older host's reply: no `has_more`.
    let reply: Response =
        serde_json::from_value(json!({"response": "archived", "threads": []})).unwrap();
    let page =
        |has_more| Response::Archived { threads: vec![], has_more, total: None, under: vec![] };
    assert_eq!(reply, page(false));
    assert_eq!(round_trip(&page(true))["has_more"], true);

    // By conversation: an older host reads it as a page of single threads,
    // and its reply says so by having no total.
    let families = Request::Archived {
        query: None,
        project: Some("/p".into()),
        limit: Some(0),
        offset: None,
        families: true,
        under: Some("t".into()),
    };
    assert_eq!(
        round_trip(&families),
        json!({
            "request": "archived", "project": "/p", "limit": 0, "families": true, "under": "t"
        })
    );
    let counted = Response::Archived {
        threads: vec![],
        has_more: true,
        total: Some(3),
        under: vec![ArchivedUnder { thread: "t".into(), conversations: 1, threads: 2 }],
    };
    let wire = round_trip(&counted);
    assert_eq!(wire["total"], 3);
    assert_eq!(wire["under"], json!([{"thread": "t", "conversations": 1, "threads": 2}]));

    // An archived summary carries its generation; a live one reads as before.
    let archived = ThreadSummary { archived_at: Some(10), archive_gen: Some(7), ..plain_summary() };
    let wire = round_trip(&archived);
    assert_eq!((wire["archived_at"].clone(), wire["archive_gen"].clone()), (json!(10), json!(7)));
    assert!(round_trip(&plain_summary()).get("archive_gen").is_none());
}

#[test]
fn archive_requests_and_replies_on_the_wire() {
    let cases = [
        (
            Request::OpenArchived { thread: "t".into(), archive_gen: 3, last: 50 },
            json!({"request": "open_archived", "thread": "t", "archive_gen": 3, "last": 50}),
        ),
        (
            Request::EarlierArchived { thread: "t".into(), archive_gen: 3, before: 9, count: 20 },
            json!({"request": "earlier_archived", "thread": "t", "archive_gen": 3,
                   "before": 9, "count": 20}),
        ),
        (
            Request::ArchiveThread { thread: "t".into(), force: false },
            json!({"request": "archive_thread", "thread": "t"}),
        ),
        (
            Request::ArchiveThread { thread: "t".into(), force: true },
            json!({"request": "archive_thread", "thread": "t", "force": true}),
        ),
        (
            Request::UnarchiveThread { thread: "t".into(), archive_gen: 3 },
            json!({"request": "unarchive_thread", "thread": "t", "archive_gen": 3}),
        ),
        (
            Request::DeleteArchivedThread { thread: "t".into(), archive_gen: 3 },
            json!({"request": "delete_archived_thread", "thread": "t", "archive_gen": 3}),
        ),
    ];
    for (request, wire) in cases {
        assert_eq!(round_trip(&request), wire);
    }
    let dropped = Response::ArchiveResult { archived: false, archive_gen: None };
    assert_eq!(round_trip(&dropped), json!({"response": "archive_result", "archived": false}));
    let kept = Response::ArchiveResult { archived: true, archive_gen: Some(4) };
    assert_eq!(round_trip(&kept)["archive_gen"], 4);
    let event = Event::ArchivedChanged;
    assert_eq!(round_trip(&event), json!({"event": "archived_changed"}));
    // An older client reads the new event as one it doesn't know.
    let unknown: Event = serde_json::from_value(json!({"event": "archived_changed_v9"})).unwrap();
    assert_eq!(unknown, Event::Unknown);
}

/// A role is left off the wire without one, and an older host's
/// request (with none) reads as none.
#[test]
fn a_new_threads_role_is_left_out_without_one() {
    let plain = NewThread { cwd: "/w/app".into(), ..Default::default() };
    assert!(round_trip(&plain).get("role").is_none());
    let with = NewThread { role: Some("coordinator".into()), ..plain };
    assert_eq!(round_trip(&with)["role"], "coordinator");
    let old: NewThread = serde_json::from_value(json!({"cwd": "/w/app", "prompt": ""})).unwrap();
    assert_eq!(old.role, None);
    assert_eq!(Feature::granted(&[Feature::Roles], &Feature::ALL), [Feature::Roles]);
}

#[test]
fn a_chat_with_no_project_is_a_flag_older_peers_never_see() {
    // The request: a flag, an empty folder, nothing else.
    let new = ClientMessage {
        id: 4,
        request: Request::NewThread(NewThread {
            projectless: true,
            prompt: "hi".into(),
            ..Default::default()
        }),
    };
    assert_eq!(
        round_trip(&new),
        json!({"id": 4, "request": "new_thread", "cwd": "", "prompt": "hi", "projectless": true})
    );
    // An ordinary one says nothing of it, as before.
    let plain = NewThread { cwd: "/w/app".into(), ..Default::default() };
    let wire = round_trip(&plain);
    assert!(wire.get("projectless").is_none(), "{wire}");
    // From an older phone: not projectless.
    let old: NewThread = serde_json::from_value(json!({"cwd": "/w/app", "prompt": ""})).unwrap();
    assert!(!old.projectless);

    // The group in the project list, by its key.
    let group = Project {
        path: PROJECTLESS_KEY.into(),
        name: "No project".into(),
        icon: None,
        threads: vec!["t-1".into()],
        git: Some(false),
        projectless: true,
        orchestrate: None,
    };
    assert_eq!(
        round_trip(&group),
        json!({"path": "hal:no-project", "name": "No project", "threads": ["t-1"],
               "git": false, "projectless": true})
    );
    assert!(!std::path::Path::new(PROJECTLESS_KEY).is_absolute());
    // A project from an older host isn't the group.
    let old: Project =
        serde_json::from_value(json!({"path": "/w/app", "name": "app", "threads": []})).unwrap();
    assert!(!old.projectless);
    let wire = round_trip(&Project { projectless: false, ..old });
    assert!(wire.get("projectless").is_none(), "{wire}");

    // Asked for by a new phone; an older host never grants it, so the phone
    // offers no "No project" there.
    let asked = [Feature::ThreadArchive, Feature::Projectless];
    let older_host = [Feature::ThreadArchive];
    assert_eq!(Feature::granted(&asked, &older_host), [Feature::ThreadArchive]);
    assert_eq!(Feature::granted(&asked, &Feature::ALL), asked);
    // An older host reads the name as one it doesn't know.
    let read: Vec<Feature> = serde_json::from_value(json!(["projectless"])).unwrap();
    assert_eq!(read, [Feature::Projectless]);
}

#[test]
fn an_account_without_its_models_reads_as_offering_all() {
    let old: Account =
        serde_json::from_value(json!({"id": "w", "name": "Work", "initials": "W"})).unwrap();
    assert!(old.models.is_empty());
    let local = Account { models: vec!["hal.claude:qwen3:8b".into()], ..old };
    assert_eq!(round_trip(&local)["models"], json!(["hal.claude:qwen3:8b"]));
}

/// An older client reads only `accounts` (Claude's) and skips the
/// catalog; a newer one reads the catalog, else `accounts` as Claude's.
#[test]
fn accounts_come_by_provider_with_claudes_kept_for_older_clients() {
    let account = |id: &str, name: &str| Account {
        id: id.into(),
        name: name.into(),
        initials: name[..1].into(),
        models: vec![],
    };
    let claude = vec![account("work", "Work"), account("home", "Home")];
    let codex = vec![account("work", "Codex work"), account("spare", "Spare")];
    let catalog = vec![
        ProviderAccounts { provider: CLAUDE.into(), accounts: claude.clone() },
        ProviderAccounts { provider: "hal.codex".into(), accounts: codex.clone() },
    ];
    let models = Response::Models {
        models: vec![],
        accounts: claude.clone(),
        effort: None,
        provider_accounts: catalog.clone(),
    };
    let wire = round_trip(&models);
    assert_eq!(wire["provider_accounts"][1]["provider"], "hal.codex");
    assert_eq!(wire["provider_accounts"][1]["accounts"][0]["id"], "work", "ids can repeat");
    // An older client: an unknown field is skipped; `accounts` is Claude's.
    #[derive(serde::Deserialize)]
    struct Older {
        accounts: Vec<Account>,
    }
    let older: Older = serde_json::from_value(wire).unwrap();
    assert_eq!(older.accounts, claude);

    // From an older host: no catalog, so Claude's list stands for it.
    let old: Response = serde_json::from_value(json!({"response": "models", "models": [],
        "accounts": [{"id": "work", "name": "Work", "initials": "W"}]}))
    .unwrap();
    let Response::Models { accounts, provider_accounts, .. } = old else { panic!() };
    assert!(provider_accounts.is_empty());
    let read = ProviderAccounts::catalog(accounts, provider_accounts);
    assert_eq!(read.len(), 1);
    assert_eq!((read[0].provider.as_str(), read[0].accounts[0].id.as_str()), (CLAUDE, "work"));
    assert!(ProviderAccounts::catalog(vec![], vec![]).is_empty());
    assert_eq!(ProviderAccounts::catalog(claude, catalog.clone()), catalog, "the catalog wins");
    assert_eq!(provider_of("hal.claude:qwen3:8b"), "hal.claude");
    assert_eq!(provider_of("bare"), "bare");

    // A summary: the provider-wide account beside Claude's old field.
    let s = ThreadSummary { provider_account: Some(account("spare", "Spare")), ..plain_summary() };
    let wire = round_trip(&s);
    assert_eq!(wire["provider_account"]["id"], "spare");
    assert!(wire.get("account").is_none());
    assert_eq!(round_trip(&plain_summary()).get("provider_account"), None);
}

#[test]
fn hal_commands_and_replies_round_trip() {
    let from = FromThread {
        id: "t-1".into(),
        title: Some("Coordinator".into()),
        background: true,
        deny: vec!["Bash(rm:*)".into()],
        ask: vec![],
    };
    let hal = Request::Hal {
        args: vec!["thread".into(), "list".into()],
        from: Some(from.clone()),
        cwd: Some("/w/app".into()),
    };
    assert_eq!(
        round_trip(&ClientMessage { id: 3, request: hal }),
        json!({"id": 3, "request": "hal", "args": ["thread", "list"],
               "from": {"id": "t-1", "title": "Coordinator", "background": true,
                        "deny": ["Bash(rm:*)"]},
               "cwd": "/w/app"})
    );
    // Neither a caller nor a folder: both left out.
    let bare = Request::Hal { args: vec!["models".into()], from: None, cwd: None };
    assert_eq!(round_trip(&bare), json!({"request": "hal", "args": ["models"]}));
    let output = ServerMessage::Reply {
        id: 3,
        result: ReplyResult::Ok(Response::HalOutput { ok: false, output: "No.".into() }),
    };
    assert_eq!(
        round_trip(&output),
        json!({"message": "reply", "id": 3,
               "ok": {"response": "hal_output", "ok": false, "output": "No."}})
    );
    let message = Event::ThreadMessage {
        op: "op-1".into(),
        thread: "t-1".into(),
        text: "Done.".into(),
        queue: true,
        from: FromThread { id: "w-9".into(), ..FromThread::default() },
    };
    assert_eq!(
        round_trip(&ServerMessage::Event(message)),
        json!({"message": "event", "event": "thread_message", "op": "op-1", "thread": "t-1",
               "text": "Done.", "queue": true, "from": {"id": "w-9"}})
    );
    for (error, wire) in [
        (None, json!({"id": 4, "request": "thread_message_result", "op": "op-1"})),
        (
            Some("No.".to_owned()),
            json!({"id": 4, "request": "thread_message_result", "op": "op-1", "error": "No."}),
        ),
    ] {
        let result = Request::ThreadMessageResult { op: "op-1".into(), error };
        assert_eq!(round_trip(&ClientMessage { id: 4, request: result }), wire);
    }
}

#[test]
fn hal_commands_need_desktop_views_and_older_peers_ignore_them() {
    // Only with desktop views: a phone never gets it.
    assert!(
        !Feature::granted(&[Feature::HalCommands], &Feature::ALL).contains(&Feature::HalCommands)
    );
    let computer = Feature::granted(&[Feature::DesktopViews, Feature::HalCommands], &Feature::ALL);
    assert!(computer.contains(&Feature::HalCommands));
    // An older host doesn't know it: never granted, and the request reads
    // as one it doesn't know, which it answers with an error.
    let old_host = [Feature::DesktopViews];
    assert!(!Feature::granted(&Feature::ALL, &old_host).contains(&Feature::HalCommands));
    let request: ClientMessage =
        serde_json::from_value(json!({"id": 1, "request": "hal_v2", "args": []})).unwrap();
    assert_eq!(request.request, Request::Unknown);
    // An older client ignores the event.
    let event: Event = serde_json::from_value(
        json!({"event": "thread_message_v2", "op": "o", "thread": "t", "text": "x"}),
    )
    .unwrap();
    assert_eq!(event, Event::Unknown);
}

// ---------------------------------------------------------------------------
// A thread whose folder is gone

#[test]
fn folder_gone_notices_round_trip() {
    let notice = |folder_gone| Item {
        id: 7,
        ix: 3,
        at: None,
        kind: ItemKind::Notice {
            text: "The worktree fix is gone.".into(),
            error: true,
            divider: false,
            folder_gone,
        },
        meta: None,
    };
    let offered = notice(Some(FolderGone {
        recreate: Some("fix".into()),
        continue_in: Some("/Users/me/app".into()),
    }));
    assert_eq!(
        round_trip(&offered),
        json!({"id": 7, "ix": 3, "kind": "notice", "text": "The worktree fix is gone.", "error": true,
               "folder_gone": {"recreate": "fix", "continue_in": "/Users/me/app"}})
    );
    // Without an offer (and from an older Mac) the field isn't there.
    let plain = round_trip(&notice(None));
    assert_eq!(
        plain,
        json!({"id": 7, "ix": 3, "kind": "notice", "text": "The worktree fix is gone.",
               "error": true})
    );
    let old: Item = serde_json::from_value(plain).unwrap();
    assert!(matches!(old.kind, ItemKind::Notice { folder_gone: None, .. }));
    // An older app reads the notice and ignores the offer.
    #[derive(Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum OldKind {
        Notice {
            text: String,
            error: bool,
        },
        #[serde(other)]
        Unknown,
    }
    let old: OldKind = serde_json::from_value(serde_json::to_value(&offered).unwrap()).unwrap();
    assert!(matches!(old, OldKind::Notice { ref text, error: true } if text.ends_with("gone.")));
}

#[test]
fn move_thread_to_folder_round_trips() {
    let request = ClientMessage {
        id: 5,
        request: Request::MoveThreadToFolder { thread: "t".into(), folder: "/Users/me/app".into() },
    };
    assert_eq!(
        round_trip(&request),
        json!({"id": 5, "request": "move_thread_to_folder", "thread": "t",
               "folder": "/Users/me/app"})
    );
    // An older Mac doesn't know it, and answers with an error.
    #[derive(Deserialize)]
    #[serde(tag = "request", rename_all = "snake_case")]
    enum OldRequest {
        Stop {
            #[expect(dead_code, reason = "only its tag is read")]
            thread: String,
        },
        #[serde(other)]
        Unknown,
    }
    let old: OldRequest = serde_json::from_value(serde_json::to_value(&request).unwrap()).unwrap();
    assert!(matches!(old, OldRequest::Unknown));
}

#[test]
fn approvals_round_trip_and_an_older_peer_ignores_them() {
    let event = Event::Approvals {
        approvals: vec![Approval {
            id: 3,
            title: "Load plugins from “app”?".into(),
            intro: "…".into(),
            items: vec![ApprovalItem { name: "tasks".into(), detail: "Run programs".into() }],
            outro: "Only load plugins from projects you trust.".into(),
            note: String::new(),
        }],
    };
    let json = serde_json::to_string(&ServerMessage::Event(event.clone())).unwrap();
    assert_eq!(serde_json::from_str::<ServerMessage>(&json).unwrap(), ServerMessage::Event(event));
    // An event an app doesn't know (from a newer host) reads as `Unknown`.
    let newer = r#"{"message":"event","event":"app_notifications_v2","notifications":[]}"#;
    assert_eq!(
        serde_json::from_str::<ServerMessage>(newer).unwrap(),
        ServerMessage::Event(Event::Unknown)
    );
    let answer: Request =
        serde_json::from_str(r#"{"request":"answer_approval","id":3,"allow":true}"#).unwrap();
    assert_eq!(answer, Request::AnswerApproval { id: 3, allow: true });
    let action: Request =
        serde_json::from_str(r#"{"request":"notification_action","id":9}"#).unwrap();
    assert_eq!(action, Request::NotificationAction { id: 9, action: None });
    assert_eq!(serde_json::to_string(&Feature::Approvals).unwrap(), r#""approvals""#);
}

#[test]
fn documents_go_by_ref_and_older_peers_skip_them() {
    let request: Request =
        serde_json::from_str(r#"{"request":"document","document":"d:00ab"}"#).unwrap();
    assert_eq!(request, Request::Document { document: ImageRef("d:00ab".into()) });
    let reply = Response::Document { data_base64: "JVBERg==".into() };
    let json = serde_json::to_value(&reply).unwrap();
    assert_eq!(json["data_base64"], "JVBERg==");
    assert_eq!(serde_json::from_value::<Response>(json).unwrap(), reply);
    assert_eq!(serde_json::to_string(&Feature::Documents).unwrap(), r#""documents""#);
    // A tool's PDFs: left out when there are none, and absent from an older
    // host's.
    let tool: Tool = serde_json::from_str(r#"{"name":"x","summary":"","input":""}"#).unwrap();
    assert!(tool.documents.is_empty());
    assert!(!serde_json::to_string(&tool).unwrap().contains("documents"));
}

#[test]
fn image_sizes_are_optional_both_ways() {
    // An older phone asks with no size: the picture as it is.
    let old: Request = serde_json::from_str(r#"{"request":"image","image":"f:1"}"#).unwrap();
    assert_eq!(old, Request::Image { image: ImageRef("f:1".into()), max_px: None });
    assert_eq!(serde_json::to_string(&old).unwrap(), r#"{"request":"image","image":"f:1"}"#);
    // A newer phone's size round-trips, and an older host, which knows
    // only the ref, still reads the request (and sends the original).
    let new = Request::Image { image: ImageRef("f:1".into()), max_px: Some(512) };
    let json = serde_json::to_string(&new).unwrap();
    assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), new);
    #[derive(Debug, serde::Deserialize, PartialEq)]
    #[serde(tag = "request", rename_all = "snake_case")]
    enum OlderHost {
        Image { image: ImageRef },
    }
    assert_eq!(
        serde_json::from_str::<OlderHost>(&json).unwrap(),
        OlderHost::Image { image: ImageRef("f:1".into()) }
    );
}

#[test]
fn read_server_message_single_pass_for_large_non_terminal_and_rejects_oversized_terminal() {
    // 1. Oversized non-terminal messages (Reply::ItemDetail, Reply::Image, Event::ViewTree)
    //    hit the single-pass fast path and deserialize cleanly.
    let detail_msg = ServerMessage::Reply {
        id: 42,
        result: ReplyResult::Ok(Response::ItemDetail(DetailChunk {
            item: 7,
            rev: 3,
            part: DetailPart::ToolOutput,
            offset: 0,
            total: (256 * 1024) as u64,
            truncated: false,
            text: "a".repeat(256 * 1024),
        })),
    };
    let detail_bytes = serde_json::to_vec(&detail_msg).unwrap();
    assert!(detail_bytes.len() > MAX_FRAME_MESSAGE);
    assert!(is_definitely_not_terminal_frame(&detail_bytes));
    assert_eq!(read_server_message(&detail_bytes).unwrap(), detail_msg);

    let image_msg = ServerMessage::Reply {
        id: 43,
        result: ReplyResult::Ok(Response::Image {
            media_type: "image/png".into(),
            data_base64: "A".repeat(MAX_FRAME_MESSAGE + 4096),
            scale: None,
        }),
    };
    let image_bytes = serde_json::to_vec(&image_msg).unwrap();
    assert!(image_bytes.len() > MAX_FRAME_MESSAGE);
    assert!(is_definitely_not_terminal_frame(&image_bytes));
    assert_eq!(read_server_message(&image_bytes).unwrap(), image_msg);

    let view_msg = ServerMessage::Event(Event::View {
        view: 1,
        rev: 2,
        plugin: "p".into(),
        nodes: vec![view::ViewNode::new(view::NodeKind::Text {
            content: "z".repeat(MAX_FRAME_MESSAGE + 4096),
            selectable: false,
        })],
    });
    let view_bytes = serde_json::to_vec(&view_msg).unwrap();
    assert!(view_bytes.len() > MAX_FRAME_MESSAGE);
    assert!(is_definitely_not_terminal_frame(&view_bytes));
    assert_eq!(read_server_message(&view_bytes).unwrap(), view_msg);

    // 2. Oversized TerminalFrame is ALWAYS rejected with ReadError::TooBig:
    //    normal key order, reordered keys, and unicode-escaped tag.
    let pad = "0".repeat(MAX_FRAME_MESSAGE + 1024);
    let normal =
        format!(r#"{{"message":"event","event":"terminal_frame","handle":1,"part":"{pad}"}}"#);
    assert!(!is_definitely_not_terminal_frame(normal.as_bytes()));
    assert!(matches!(read_server_message(normal.as_bytes()), Err(ReadError::TooBig)));

    let reordered =
        format!(r#"{{"handle":1,"part":"{pad}","message":"event","event":"terminal_frame"}}"#);
    assert!(!is_definitely_not_terminal_frame(reordered.as_bytes()));
    assert!(matches!(read_server_message(reordered.as_bytes()), Err(ReadError::TooBig)));

    let escaped =
        format!(r#"{{"message":"event","event":"\u0074erminal_frame","handle":1,"part":"{pad}"}}"#);
    assert!(!is_definitely_not_terminal_frame(escaped.as_bytes()));
    assert!(matches!(read_server_message(escaped.as_bytes()), Err(ReadError::TooBig)));

    // 3. Crafted oversized duplicate-tag payloads must always be rejected (never Ok).
    let dup_event = format!(
        r#"{{"message":"event","event":"projects","projects":[],"pad":"{pad}","event":"terminal_frame"}}"#
    );
    assert!(read_server_message(dup_event.as_bytes()).is_err());

    let dup_message = format!(
        r#"{{"message":"reply","id":1,"ok":{{"ok":true}},"pad":"{pad}","message":"event","event":"terminal_frame"}}"#
    );
    assert!(read_server_message(dup_message.as_bytes()).is_err());
}

#[test]
fn selected_occurrences_group_by_identity_and_preserve_utf16_positions() {
    let select =
        |start, end, id: &str| Mention { start, end, target: MentionTarget::Thread(id.into()) };
    let text = "😀 @A @A @A";
    let picks = [select(3, 5, "a"), select(6, 8, "b"), select(9, 11, "a")];
    assert_eq!(
        mention_ranges(text, &picks).unwrap(),
        vec![(&picks[0].target, "5-7,11-13".into()), (&picks[1].target, "8-10".into())]
    );
    for bad in [select(1, 3, "a"), select(-1, 0, "a"), select(4, 4, "a"), select(9, 12, "a")] {
        assert!(mention_ranges(text, &[bad]).is_err());
    }
    assert!(mention_ranges(text, &[picks[0].clone(), picks[0].clone()]).is_err());
    round_trip(&Response::Issues { rows: Vec::new() });
    round_trip(&Request::NewThread(NewThread {
        prompt: text.into(),
        mentions: picks.to_vec(),
        ..Default::default()
    }));
}

#[test]
fn agent_panes_require_desktop_views_and_round_trip() {
    assert!(Feature::granted(&[Feature::AgentPanes], &Feature::ALL).is_empty());
    assert!(Feature::granted(&Feature::ALL, &Feature::ALL).contains(&Feature::AgentPanes));
    let msg = Event::AgentPane {
        op: "a".into(),
        thread: "t".into(),
        project: Some("/app".into()),
        args: vec!["file:/app/main.rs".into(), "--tab".into()],
        check: false,
    };
    let wire = round_trip(&ServerMessage::Event(msg));
    assert_eq!(wire["event"], "agent_pane");
    for result in [Ok("pane-1".to_string()), Err("missing pane".to_string())] {
        let request = Request::PaneResult { op: "a".into(), result };
        assert_eq!(round_trip(&ClientMessage { id: 2, request })["request"], "pane_result");
    }
}

/// A panel says which threads it's for; an older host says nothing, and
/// an older client reads the rest as before.
#[test]
fn a_panel_offer_says_which_threads_it_is_for() {
    let json = r#"{"plugin":"p","panel":"run","title":"Run","scope":"thread"}"#;
    let older: PanelOffer = serde_json::from_str(json).unwrap();
    assert!(older.shows_for(Some("t1")) && older.shows_for(None));
    assert!(!serde_json::to_string(&older).unwrap().contains("threads"));
    let limited = PanelOffer { threads: Some(vec!["t1".into()]), ..older.clone() };
    let limited: PanelOffer = serde_json::from_value(round_trip(&limited)).unwrap();
    assert!(limited.shows_for(Some("t1")));
    assert!(!limited.shows_for(Some("t2")) && !limited.shows_for(None));
    // For no thread yet: not the same as an older host's silence.
    let nobody = round_trip(&PanelOffer { threads: Some(Vec::new()), ..older });
    let nobody: PanelOffer = serde_json::from_value(nobody).unwrap();
    assert!(!nobody.shows_for(Some("t1")));
}

/// A project says whether its new threads start with Orchestrate on. Off
/// isn't the same as an older host's silence, which offers none.
#[test]
fn projects_say_whether_new_threads_orchestrate() {
    let json = r#"{"path":"/repo","name":"repo","threads":[]}"#;
    let older: Project = serde_json::from_str(json).unwrap();
    assert_eq!(older.orchestrate, None);
    assert!(!serde_json::to_string(&older).unwrap().contains("orchestrate"));
    for on in [true, false] {
        let wire = round_trip(&Project { orchestrate: Some(on), ..older.clone() });
        assert_eq!(wire["orchestrate"], on);
    }
}
