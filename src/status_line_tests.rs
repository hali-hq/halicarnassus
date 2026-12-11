#![expect(
    clippy::significant_drop_tightening,
    reason = "each test's thread lives for the whole test, on purpose"
)]

use serde_json::json;

use super::*;
use crate::{
    agent::PermissionMode,
    thread::{Outgoing, OutgoingState, PermissionState, ThreadStatus},
};

fn tool(name: &str, input: serde_json::Value, pending: bool) -> ItemKind {
    let permission = pending.then(|| {
        PermissionState::Pending(crate::agent::protocol::PermissionRequest {
            request_id: "r1".into(),
            tool_name: name.into(),
            input: input.clone(),
            description: None,
            tool_use_id: None,
            suggestions: Vec::new(),
        })
    });
    ItemKind::Tool(Box::new(ToolCall {
        id: format!("tool-{name}"),
        name: name.into(),
        partial_input: String::new(),
        input,
        output: None,
        permission,
        subagent: Vec::new(),
        answers: None,
        expanded: false,
    }))
}

fn said(text: &str) -> ItemKind {
    ItemKind::Assistant { text: text.into(), streaming: false }
}

fn new_thread() -> Thread {
    Thread::new("/repo".into(), None, None, PermissionMode::Auto)
}

#[test]
fn a_prompt_says_what_the_phone_notification_says() {
    gpui::TestAppContext::single().update(|cx| {
        let mut t = new_thread();
        let ix = t.push_for_test(tool("Bash", json!({"command": "cargo test -p store"}), true));
        assert_eq!(line(&t, cx).as_deref(), Some("Bash: cargo test -p store"));
        let id = t.held_tail().0[ix].id;
        let told = crate::remote::convert::needs_input(&t, id, "repo").unwrap();
        assert_eq!(told.body, "Bash: cargo test -p store", "notifications unchanged");

        let mut t = new_thread();
        let questions = json!({"questions": [{"question": "Passkeys only, or OAuth too?"}]});
        t.push_for_test(tool(QUESTION_TOOL, questions, true));
        assert_eq!(line(&t, cx).as_deref(), Some("Passkeys only, or OAuth too?"));
    });
}

#[test]
fn an_undelivered_message_is_said() {
    gpui::TestAppContext::single().update(|cx| {
        let mut t = new_thread();
        t.outbox.push(Outgoing {
            id: 1,
            text: "push it".into(),
            attachments: Vec::new(),
            state: OutgoingState::Queued,
            submitted_at_ms: None,
            delivery: String::new(),
            unconfirmed: true,
            release_on_answer: false,
            envelope: None.into(),
        });
        assert_eq!(line(&t, cx).as_deref(), Some("A message may not have been delivered"));
    });
}

#[test]
fn a_running_turn_says_its_latest_tool_call() {
    gpui::TestAppContext::single().update(|cx| {
        let mut t = new_thread();
        t.status = ThreadStatus::Running;
        t.push_for_test(tool("Bash", json!({"command": "cargo test"}), false));
        t.push_for_test(said("Now the parser."));
        t.push_for_test(tool("Edit", json!({"file_path": "/repo/src/parser/stream.rs"}), false));
        assert_eq!(line(&t, cx).as_deref(), Some("Edit: src/parser/stream.rs"));
        // A turn that hasn't called a tool yet says nothing of the last one's.
        t.push_for_test(ItemKind::TurnEnd { result: Default::default(), turn_cost: None });
        t.push_for_test(said("Looking."));
        assert_eq!(line(&t, cx), None);
    });
}

#[test]
fn an_idle_thread_says_what_its_last_turn_left() {
    gpui::TestAppContext::single().update(|cx| {
        let mut t = new_thread();
        assert_eq!(line(&t, cx), None);
        t.set_turn_line_for_test(Some("Should I merge it?"));
        assert_eq!(line(&t, cx).as_deref(), Some("Should I merge it?"));
        // A prompt is more pressing.
        t.push_for_test(tool("Bash", json!({"command": "rm -rf target"}), true));
        assert_eq!(line(&t, cx).as_deref(), Some("Bash: rm -rf target"));
    });
}

#[test]
fn an_ended_turn_leaves_its_question_or_last_sentence() {
    let item = |id, kind| Item {
        id,
        kind,
        at: None,
        fork_from: None,
        message: None,
        git: None,
        turn_id: None,
    };
    let asking = item(2, said("Tests pass.\n\n**Should I tag v0.5.0 now?**"));
    let turn = [item(1, said("Looking.")), asking];
    assert_eq!(ended(&turn, turn.get(1)).as_deref(), Some("Should I tag v0.5.0 now?"));
    let done = [item(1, said("Done: all green. Updated three badges and checked the links."))];
    assert_eq!(ended(&done, None).as_deref(), Some("Updated three badges and checked the links."));
    let code = [item(1, said("Tag v0.5.0 is out.\n\n```sh\ngit push\n```"))];
    assert_eq!(ended(&code, None).as_deref(), Some("Tag v0.5.0 is out."));
    assert_eq!(ended(&[item(1, said("  "))], None), None);
    // A failed turn says why first, as the phone's notification does.
    let failed = [
        item(1, said("Trying again.")),
        item(
            2,
            ItemKind::Notice { text: "Rate limit reached".into(), error: true, divider: false },
        ),
    ];
    assert_eq!(ended(&failed, None).as_deref(), Some("Rate limit reached"));
    assert_eq!(ended(&[], None), None);
}
