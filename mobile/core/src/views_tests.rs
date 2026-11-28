use super::*;

fn tool(name: &str, input: &str, summary: &str) -> proto::Tool {
    proto::Tool {
        name: name.into(),
        summary: summary.into(),
        input: input.into(),
        output: None,
        permission: None,
        questions: Vec::new(),
        answers: Vec::new(),
        images: Vec::new(),
    }
}

/// What a Welcome names the Mac's plugins.
fn plugins() -> Vec<proto::PluginName> {
    [("halicarnassus.tasks", "Tasks"), ("halicarnassus.github-pr", "GitHub PR")]
        .map(|(id, name)| proto::PluginName { id: id.into(), name: name.into() })
        .to_vec()
}

/// A `hal` call's view, from its args as JSON (and the Mac's summary).
fn hal(args: &str, summary: &str, plugins: &[proto::PluginName]) -> HalCallView {
    let input = format!(r#"{{"args": {args}}}"#);
    tool_view(&tool(hal_call::TOOL, &input, summary), plugins).hal_call.expect("a hal call")
}

#[test]
fn thread_send_names_the_thread_and_leaves_the_message_as_detail() {
    let call = hal(
        r#"["thread", "send", "fb05110c-0000-4000-8000-000000000000", "--", "New smoke test: it's green"]"#,
        "",
        &plugins(),
    );
    assert_eq!(call.title, "Halicarnassus · Thread · send fb05110c");
    assert_eq!(call.detail, "New smoke test: it's green");
    assert_eq!(
        call.command_line,
        r"hal thread send fb05110c-0000-4000-8000-000000000000 -- 'New smoke test: it'\''s green'"
    );
}

#[test]
fn plugin_calls_use_the_macs_names() {
    let call = hal(r#"["call", "tasks", "list"]"#, "", &plugins());
    assert_eq!(call.title, "Halicarnassus · Tasks · list");
    assert_eq!((call.detail.as_str(), call.command_line.as_str()), ("", "hal call tasks list"));
    let call = hal(r#"["call", "github-pr", "show", 12]"#, "", &plugins());
    assert_eq!(call.title, "Halicarnassus · GitHub PR · show");
    assert_eq!(call.detail, "12");
    // An older Mac sends no names: the id stands in.
    assert_eq!(
        hal(r#"["call", "github-pr", "show"]"#, "", &[]).title,
        "Halicarnassus · Github-pr · show"
    );
}

#[test]
fn other_commands_read_as_command_and_target() {
    let call = hal(r#"["build", "hal.layouts"]"#, "", &plugins());
    assert_eq!(call.title, "Halicarnassus · Build · hal.layouts");
    assert_eq!((call.detail.as_str(), call.command_line.as_str()), ("", "hal build hal.layouts"));
}

#[test]
fn an_empty_call_is_just_the_app() {
    let call = hal("[]", "hal", &plugins());
    assert_eq!(
        (call.title.as_str(), call.detail.as_str(), call.command_line.as_str()),
        ("Halicarnassus", "", "hal")
    );
}

#[test]
fn input_cut_short_falls_back_to_the_summary() {
    let summary = "hal thread send fb05110c -- 'New sm…";
    let cut = r#"{"args": ["thread", "send", "fb05110c", "--", "New sm"#;
    let call = tool_view(&tool(hal_call::TOOL, cut, summary), &plugins()).hal_call.unwrap();
    assert_eq!(call.title, "Halicarnassus · Thread · send fb05110c");
    assert_eq!(call.detail, "'New sm…");
    assert_eq!(call.command_line, summary, "the Mac's command line, as it came");
    // Input that parses but isn't the tool's shape: the same.
    let odd = tool_view(&tool(hal_call::TOOL, r#"{"args": "x"}"#, "hal whoami"), &[]);
    assert_eq!(odd.hal_call.unwrap().title, "Halicarnassus · Who am I");
}

#[test]
fn other_tools_have_no_hal_call() {
    let bash = tool_view(&tool("Bash", r#"{"args": ["build", "x"]}"#, "build x"), &plugins());
    assert_eq!(bash.hal_call, None);
}

#[test]
fn replies_link_their_pictures_once_each() {
    let image = |target: &str, r: &str| proto::LinkedImage {
        target: target.into(),
        image: proto::ImageRef(r.into()),
    };
    let item = proto::Item {
        id: 1,
        ix: 0,
        at: None,
        kind: proto::ItemKind::Assistant {
            text: "[a](/a.png), [b](file:///a.png) and [c](/c.png)".into(),
            streaming: false,
            // Two links can name one file.
            images: vec![
                image("/a.png", "f:a"),
                image("file:///a.png", "f:a"),
                image("/c.png", "f:c"),
            ],
        },
    };
    let ItemBody::Assistant { blocks, images, .. } = item_view(&item, 0, &[]).body else {
        panic!("an assistant item")
    };
    assert_eq!(images, ["f:a", "f:c"]);
    let crate::MdBlock::Paragraph { spans } = &blocks[0] else { panic!() };
    let tappable: Vec<_> =
        spans.iter().filter_map(|s| Some((s.text.as_str(), s.image.as_deref()?))).collect();
    assert_eq!(tappable, [("a", "f:a"), ("b", "f:a"), ("c", "f:c")]);
}
