use super::*;

fn view(name: &str, input: &str) -> Option<InputView> {
    read_tool_input(name.into(), input.into())
}

fn lines(view: Option<InputView>) -> Vec<(LineKind, String)> {
    let Some(InputView::Lines { lines, .. }) = view else { panic!("not lines: {view:?}") };
    lines.into_iter().map(|line| (line.kind, line.text)).collect()
}

#[test]
fn a_command_reads_as_a_shell_line() {
    let got = lines(view("Bash", r#"{"command": "make demo\n  --fast"}"#));
    assert_eq!(
        got,
        [(LineKind::Command, "$ make demo".into()), (LineKind::Command, "  --fast".into())]
    );
}

#[test]
fn claude_edits_read_as_removed_then_added_lines() {
    let got = lines(view(
        "Edit",
        r#"{"file_path": "/a.txt", "old_string": "red", "new_string": "blue\ngreen"}"#,
    ));
    assert_eq!(
        got,
        [
            (LineKind::Removed, "- red".into()),
            (LineKind::Added, "+ blue".into()),
            (LineKind::Added, "+ green".into()),
        ]
    );
    let multi = r#"{"edits": [{"old_string": "a", "new_string": "b"}, {"old_string": "c", "new_string": "d"}]}"#;
    let kinds: Vec<LineKind> = lines(view("MultiEdit", multi)).into_iter().map(|l| l.0).collect();
    use LineKind::{Added, Gap, Removed};
    assert_eq!(kinds, [Removed, Added, Gap, Removed, Added]);
}

#[test]
fn a_codex_edit_shows_its_unified_diff_with_each_files_headers() {
    let diff = "--- a/one.txt\n+++ b/one.txt\n@@ -1 +1 @@\n-old\n+new\n same\n--- a/two.txt\n+++ b/two.txt\n@@ -2 +2 @@\n--- dashes\n+x";
    let input =
        serde_json::json!({"file_path": "one.txt", "files": ["one.txt", "two.txt"], "diff": diff});
    let got = lines(view("Edit", &input.to_string()));
    use LineKind::{Added, Header, Plain, Removed};
    let kinds: Vec<LineKind> = got.iter().map(|l| l.0).collect();
    assert_eq!(
        kinds,
        [Header, Header, Header, Removed, Added, Plain, Header, Header, Header, Removed, Added]
    );
    assert_eq!(got[9].1, "--- dashes");
    // A new file's text, with no hunk.
    let added = lines(view("Edit", r#"{"file_path": "n.txt", "diff": "hello\nworld"}"#));
    assert_eq!(added, [(Plain, "hello".into()), (Plain, "world".into())]);
}

#[test]
fn what_it_cant_read_shows_the_source() {
    // An approval that names only the file.
    assert_eq!(view("Edit", r#"{"file_path": "/a.txt"}"#), None);
    // Cut short, or still streaming in.
    assert_eq!(view("Edit", r#"{"file_path": "/a.txt", "old_string": "re"#), None);
    assert_eq!(view("Write", ""), None);
    // A tool it doesn't know, and a known one in another shape.
    assert_eq!(view("Frobnicate", r#"{"command": "x"}"#), None);
    assert_eq!(view("Bash", r#"{"cmd": "x"}"#), None);
    assert_eq!(view("TodoWrite", r#"{"todos": [{"status": "completed"}]}"#), None);
}

#[test]
fn writes_todos_and_plans_read_as_the_mac_shows_them() {
    let write = lines(view("Write", r#"{"file_path": "/a", "content": "one\ntwo"}"#));
    assert_eq!(write, [(LineKind::Plain, "one".into()), (LineKind::Plain, "two".into())]);
    let todos = r#"{"todos": [{"content": "A", "status": "completed"}, {"content": "B", "status": "in_progress"}, {"content": "C", "status": "pending"}]}"#;
    let Some(InputView::Todos { items }) = view("TodoWrite", todos) else { panic!() };
    let got: Vec<TodoStatus> = items.iter().map(|t| t.status).collect();
    assert_eq!(got, [TodoStatus::Done, TodoStatus::InProgress, TodoStatus::Pending]);
    let Some(InputView::Plan { blocks }) =
        view("ExitPlanMode", r##"{"plan": "# Plan\n\n- step"}"##)
    else {
        panic!()
    };
    assert_eq!(blocks.len(), 2);
}

#[test]
fn sub_steps_read_from_their_detail() {
    let json = r#"[{"step": "text", "text": "Looking"}, {"step": "tool", "id": "1", "name": "Read", "summary": "a.rs", "status": "running"}, {"step": "tool", "id": "2", "name": "mcp__hal__hal", "summary": "hal thread list", "status": "failed"}, {"step": "new"}]"#;
    let steps = read_sub_steps(json.into()).expect("parses");
    assert_eq!(steps.len(), 3);
    assert!(matches!(&steps[0], SubStepView::Text { .. }));
    assert_eq!(
        steps[1],
        SubStepView::Tool {
            title: "Read".into(),
            detail: "a.rs".into(),
            status: StepStatus::Running
        }
    );
    let SubStepView::Tool { title, status, .. } = &steps[2] else { panic!() };
    assert_eq!((title.as_str(), *status), ("Halicarnassus · Thread · list", StepStatus::Failed));
    // Cut at the Mac's limit: not a list.
    assert_eq!(read_sub_steps(r#"[{"step": "text", "te"#.into()), None);
}

#[test]
fn the_row_cuts_each_side_of_an_edit_at_forty_lines() {
    let side = |word: &str, n: usize| vec![word; n].join("\n");
    let input = serde_json::json!({"old_string": side("a", 45), "new_string": side("b", 3)});
    let Some(InputView::Lines { lines, preview }) = view("Edit", &input.to_string()) else {
        panic!()
    };
    assert_eq!(lines.len(), 48);
    let kinds: Vec<LineKind> = preview.iter().map(|l| l.kind).collect();
    assert_eq!(kinds.len(), 44);
    assert_eq!((kinds[40], preview[40].text.as_str()), (LineKind::More, "5"));
    assert_eq!(kinds[41..], [LineKind::Added; 3]);
}
