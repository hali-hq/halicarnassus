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
        image_captions: Vec::new(),
        documents: Vec::new(),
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
    tool_view(&tool(hal_call::TOOL, &input, summary), None, plugins).hal_call.expect("a hal call")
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
    let call = tool_view(&tool(hal_call::TOOL, cut, summary), None, &plugins()).hal_call.unwrap();
    assert_eq!(call.title, "Halicarnassus · Thread · send fb05110c");
    assert_eq!(call.detail, "'New sm…");
    assert_eq!(call.command_line, summary, "the Mac's command line, as it came");
    // Input that parses but isn't the tool's shape: the same.
    let odd = tool_view(&tool(hal_call::TOOL, r#"{"args": "x"}"#, "hal whoami"), None, &[]);
    assert_eq!(odd.hal_call.unwrap().title, "Halicarnassus · Who am I");
}

#[test]
fn other_tools_have_no_hal_call() {
    let bash = tool_view(&tool("Bash", r#"{"args": ["build", "x"]}"#, "build x"), None, &plugins());
    assert_eq!(bash.hal_call, None);
}

/// A finished `hal call preview …` call (`args` as JSON) that showed
/// `images` with `captions` (as the Mac sends them).
fn shown(args: &str, images: &[&str], captions: &[&str]) -> ToolView {
    let mut call = tool(hal_call::TOOL, &format!(r#"{{"args": {args}}}"#), "");
    call.output =
        Some(proto::ToolOutput { text: "Showing".into(), error: false, truncated: false });
    call.images = images.iter().map(|i| proto::ImageRef((*i).into())).collect();
    call.image_captions = captions.iter().map(|c| (*c).into()).collect();
    tool_view(&call, None, &[])
}

#[test]
fn a_captioned_preview_is_a_card_of_its_pictures() {
    let view = shown(
        r#"["call", "preview", "show", "--title", "Tab bar fix", "--caption", "6 tabs, dark", "a.png", "b.png"]"#,
        &["f:a", "f:b"],
        &["6 tabs, dark", ""],
    );
    assert_eq!(view.image_captions, ["6 tabs, dark", ""]);
    let card = view.preview.expect("a card");
    assert_eq!(card.title.as_deref(), Some("Tab bar fix"));
    assert_eq!(card.about, "Tab bar fix");
    assert_eq!(
        card.pictures,
        [
            PictureView { image: "f:a".into(), caption: Some("6 tabs, dark".into()) },
            PictureView { image: "f:b".into(), caption: None },
        ]
    );
    // It still reads as a hal call, for a row that wants it.
    assert_eq!(view.hal_call.unwrap().detail, "Tab bar fix");
}

#[test]
fn an_untitled_preview_is_about_its_file_or_how_many() {
    let one = shown(r#"["call", "hal.preview", "show-at", 0, "/tmp/shot.png"]"#, &["f:a"], &[]);
    let card = one.preview.unwrap();
    assert_eq!((card.title, card.about.as_str()), (None, "shot.png"));
    // An older Mac sends no captions: each picture has none.
    assert_eq!(one.image_captions, [""]);
    assert_eq!(card.pictures[0].caption, None);
    let two = shown(r#"["call", "preview", "show", "a.png", "b.png"]"#, &["f:a", "f:b"], &[]);
    assert_eq!(two.preview.unwrap().about, "2 pictures");
}

#[test]
fn only_a_finished_successful_show_of_pictures_is_a_card() {
    let args = r#"["call", "preview", "show", "a.png"]"#;
    assert!(shown(args, &["f:a"], &[]).preview.is_some());
    // Nothing a phone may have (a PDF, a file elsewhere).
    assert_eq!(shown(args, &[], &[]).preview, None);
    // Another method, another plugin.
    assert_eq!(shown(r#"["call", "preview", "close"]"#, &["f:a"], &[]).preview, None);
    assert_eq!(shown(r#"["call", "tasks", "show", "a.png"]"#, &["f:a"], &[]).preview, None);
    // Running, or failed.
    let mut call = tool(hal_call::TOOL, &format!(r#"{{"args": {args}}}"#), "");
    call.images = vec![proto::ImageRef("f:a".into())];
    assert_eq!(tool_view(&call, None, &[]).preview, None);
    call.output =
        Some(proto::ToolOutput { text: "No such file".into(), error: true, truncated: false });
    assert_eq!(tool_view(&call, None, &[]).preview, None);
    // A Bash call that happens to have the same words.
    let mut bash = call.clone();
    bash.name = "Bash".into();
    bash.output = Some(proto::ToolOutput { text: String::new(), error: false, truncated: false });
    assert_eq!(tool_view(&bash, None, &[]).preview, None);
}

#[test]
fn a_preview_whose_words_dont_read_has_no_title() {
    // Two --title: an error, so the card falls back to its pictures.
    let view = shown(
        r#"["call", "preview", "show", "--title", "a", "--title", "b", "x.png"]"#,
        &["f:a"],
        &[],
    );
    let card = view.preview.unwrap();
    assert_eq!((card.title, card.about.as_str()), (None, "1 picture"));
}

#[test]
fn a_cut_short_input_leaves_the_title_to_the_quoted_summary_unread() {
    // Cut at TEXT_LIMIT: not whole JSON, so the words come from the summary,
    // whose quotes would make a title of `'Tab`.
    let mut call = tool(
        hal_call::TOOL,
        r#"{"args": ["call", "preview", "show", "--title", "Tab bar", "a.png"#,
        "hal call preview show --title 'Tab bar' a.png b.png",
    );
    call.output =
        Some(proto::ToolOutput { text: "Showing".into(), error: false, truncated: false });
    call.images = vec![proto::ImageRef("f:a".into()), proto::ImageRef("f:b".into())];
    let card = tool_view(&call, None, &[]).preview.expect("still a card");
    assert_eq!((card.title, card.about.as_str(), card.start), (None, "2 pictures", 0));
}

#[test]
fn the_heading_opens_where_the_call_started_when_nothing_was_dropped() {
    let args = r#"["call", "preview", "show-at", 1, "a.png", "b.png"]"#;
    assert_eq!(shown(args, &["f:a", "f:b"], &[]).preview.unwrap().start, 1);
    // A file the phone can't have: the index no longer lines up.
    let args = r#"["call", "preview", "show-at", 2, "x.pdf", "a.png", "b.png"]"#;
    assert_eq!(shown(args, &["f:a", "f:b"], &[]).preview.unwrap().start, 0);
    // A blank path names nothing: the parser drops it and moves the start
    // back with the files after it, as the Mac's pictures do.
    let args = r#"["call", "preview", "show-at", 2, "", "a.png", "b.png"]"#;
    assert_eq!(shown(args, &["f:a", "f:b"], &[]).preview.unwrap().start, 1);
    // Past the end: the last, as the preview clamps it.
    let args = r#"["call", "preview", "show-at", 9, "a.png", "b.png"]"#;
    assert_eq!(shown(args, &["f:a", "f:b"], &[]).preview.unwrap().start, 1);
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
        meta: None,
    };
    let ItemBody::Assistant { blocks, images, .. } = item_view(&item, 0, &[], &[]).body else {
        panic!("an assistant item")
    };
    assert_eq!(images, ["f:a", "f:c"]);
    let crate::MdBlock::Paragraph { spans } = &blocks[0] else { panic!() };
    let tappable: Vec<_> =
        spans.iter().filter_map(|s| Some((s.text.as_str(), s.image.as_deref()?))).collect();
    assert_eq!(tappable, [("a", "f:a"), ("b", "f:a"), ("c", "f:c")]);
}

fn wire_summary() -> proto::ThreadSummary {
    proto::ThreadSummary {
        id: "t".into(),
        title: None,
        project: "/p".into(),
        cwd: "/p".into(),
        branch: None,
        worktree_status: None,
        status: proto::ThreadStatus::Idle,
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

fn levels(l: &[&str]) -> Vec<String> {
    l.iter().map(|l| (*l).to_owned()).collect()
}

#[test]
fn the_status_line_and_turn_start_come_through() {
    let running = ThreadInfo::from(proto::ThreadSummary {
        status: proto::ThreadStatus::Running,
        status_line: Some("Bash: cargo test".into()),
        turn_started_at: Some(1_700_000_000_000),
        ..wire_summary()
    });
    assert_eq!(running.status_line.as_deref(), Some("Bash: cargo test"));
    assert_eq!(running.turn_started_at, Some(1_700_000_000_000));
    // An older Mac sends neither.
    let old = ThreadInfo::from(wire_summary());
    assert_eq!((old.status_line, old.turn_started_at), (None, None));
}

#[test]
fn a_question_comes_through_as_a_finished_alert_marked_asked() {
    let note = |kind| proto::Notification {
        thread: "t".into(),
        kind,
        title: "Fix".into(),
        body: "Merge it?".into(),
    };
    let asked = NotificationInfo::from(note(proto::NotificationKind::Asked));
    assert_eq!(
        (asked.kind, asked.asked, asked.body.as_str()),
        (NotificationKind::Finished, true, "Merge it?")
    );
    assert!(!NotificationInfo::from(note(proto::NotificationKind::Finished)).asked);
    // The question's item id comes through; an older Mac sends none.
    assert_eq!(
        ThreadInfo::from(proto::ThreadSummary { asked: Some(7), ..wire_summary() }).asked,
        Some(7)
    );
    assert_eq!(ThreadInfo::from(wire_summary()).asked, None);
}

#[test]
fn threads_show_their_model_and_the_effort_the_desktop_shows() {
    let info = ThreadInfo::from(proto::ThreadSummary {
        model: Some("hal.claude:opus".into()),
        model_id: Some("hal.claude:claude-opus-5-5".into()),
        model_name: Some("Opus 5.5".into()),
        effort: Some("medium".into()),
        effort_levels: levels(&["low", "medium", "high"]),
        mode: Some(proto::PermissionMode::AcceptEdits),
        ..wire_summary()
    });
    assert_eq!(info.model_name.as_deref(), Some("Opus 5.5"));
    assert_eq!(info.model_id.as_deref(), Some("hal.claude:claude-opus-5-5"));
    assert_eq!(info.effort.as_deref(), Some("medium"));
    assert_eq!(info.mode, Some(PermissionMode::AcceptEdits));

    // None chosen, or one the model doesn't take: what the desktop pins.
    let pinned = |effort: Option<&str>, l: &[&str]| {
        ThreadInfo::from(proto::ThreadSummary {
            effort: effort.map(Into::into),
            effort_levels: levels(l),
            ..wire_summary()
        })
        .effort
    };
    assert_eq!(pinned(None, &["low", "high", "max"]).as_deref(), Some("high"));
    assert_eq!(pinned(Some("xhigh"), &["low", "medium"]).as_deref(), Some("medium"));
    assert_eq!(pinned(Some("high"), &[]), None);

    // An older Mac: no name, no mode; the value stands in for the name.
    let old = ThreadInfo::from(proto::ThreadSummary {
        model: Some("hal.codex:gpt-5.5".into()),
        mode: Some(proto::PermissionMode::Unknown),
        ..wire_summary()
    });
    assert_eq!(old.model_name.as_deref(), Some("gpt-5.5"));
    assert_eq!(old.mode, None);
    assert_eq!(old.context, None);
    assert!(old.outbox.is_empty());
    assert!(!old.pending_question);
    assert!(!old.background);
    assert_eq!((old.bg_agents, old.bg_commands), (0, 0));
    assert_eq!(old.provider, None);
    assert!(!old.started);

    // The provider it runs on, and whether another one's model hands it over.
    let started = ThreadInfo::from(proto::ThreadSummary {
        provider: Some("Codex".into()),
        started: true,
        ..wire_summary()
    });
    assert_eq!(started.provider.as_deref(), Some("Codex"));
    assert!(started.started);

    // Pending question, background flag and background task counts pass through (saturating at i32::MAX).
    let with_status = ThreadInfo::from(proto::ThreadSummary {
        needs_input: true,
        pending_question: true,
        background: true,
        bg_agents: 2,
        bg_commands: u32::MAX,
        ..wire_summary()
    });
    assert!(with_status.pending_question);
    assert!(with_status.background);
    assert_eq!(with_status.bg_agents, 2);
    assert_eq!(with_status.bg_commands, i32::MAX);

    // Outbox messages carry state, attachment count and sender; unknown states drop.
    let with_outbox = ThreadInfo::from(proto::ThreadSummary {
        outbox: vec![
            proto::Outgoing {
                id: 1,
                text: "check tests".into(),
                state: proto::OutgoingState::Steering,
                attachments: 0,
                sender: None,
                unconfirmed: false,
            },
            proto::Outgoing {
                id: 2,
                text: "then push".into(),
                state: proto::OutgoingState::Queued,
                attachments: 2,
                sender: Some("the mobile app · Pixel 9".into()),
                unconfirmed: false,
            },
            proto::Outgoing {
                id: 3,
                text: "future state".into(),
                state: proto::OutgoingState::Unknown,
                attachments: 0,
                sender: None,
                unconfirmed: false,
            },
        ],
        ..wire_summary()
    });
    assert_eq!(
        with_outbox.outbox,
        vec![
            OutgoingMessage {
                id: 1,
                text: "check tests".into(),
                state: OutgoingState::Steering,
                attachments: 0,
                sender: None,
            },
            OutgoingMessage {
                id: 2,
                text: "then push".into(),
                state: OutgoingState::Queued,
                attachments: 2,
                sender: Some("Pixel 9".into()),
            },
        ]
    );
}

#[test]
fn user_sender_strips_legacy_mobile_app_prefix() {
    let legacy = item_view(
        &proto::Item {
            id: 1,
            ix: 0,
            at: None,
            kind: proto::ItemKind::User {
                text: "hi".into(),
                images: vec![],
                sender: Some("the mobile app · Pixel 9".into()),
                from_other: None,
            },
            meta: None,
        },
        0,
        &[],
        &[],
    );
    assert_eq!(
        legacy.body,
        ItemBody::User {
            text: "hi".into(),
            images: vec![],
            sender: Some("Pixel 9".into()),
            from_other: false,
        }
    );

    let clean = item_view(
        &proto::Item {
            id: 2,
            ix: 1,
            at: None,
            kind: proto::ItemKind::User {
                text: "hi".into(),
                images: vec![],
                sender: Some("Pixel 9".into()),
                from_other: Some(false),
            },
            meta: None,
        },
        1,
        &[],
        &[],
    );
    assert_eq!(
        clean.body,
        ItemBody::User {
            text: "hi".into(),
            images: vec![],
            sender: Some("Pixel 9".into()),
            from_other: false,
        }
    );

    let other_thread = item_view(
        &proto::Item {
            id: 3,
            ix: 2,
            at: None,
            kind: proto::ItemKind::User {
                text: "report".into(),
                images: vec![],
                sender: Some("“Worker”".into()),
                from_other: None,
            },
            meta: None,
        },
        2,
        &[],
        &[],
    );
    assert_eq!(
        other_thread.body,
        ItemBody::User {
            text: "report".into(),
            images: vec![],
            sender: Some("“Worker”".into()),
            from_other: true,
        }
    );

    let plugin = item_view(
        &proto::Item {
            id: 4,
            ix: 3,
            at: None,
            kind: proto::ItemKind::User {
                text: "scheduled run".into(),
                images: vec![],
                sender: Some("Schedules".into()),
                from_other: Some(true),
            },
            meta: None,
        },
        3,
        &[],
        &[],
    );
    assert_eq!(
        plugin.body,
        ItemBody::User {
            text: "scheduled run".into(),
            images: vec![],
            sender: Some("Schedules".into()),
            from_other: true,
        }
    );
}

#[test]
fn context_usage_reads_as_the_desktops_meter() {
    let slice = |id: &str, tokens: u64, kind: proto::ContextKind| proto::ContextSlice {
        id: id.into(),
        name: id.to_uppercase(),
        tokens,
        kind,
    };
    let usage = |total: u64, auto_compact_at: Option<u64>| proto::ContextUsage {
        total_tokens: total,
        max_tokens: 200_000,
        auto_compact_at,
        slices: vec![
            slice("system_prompt", 3_000, proto::ContextKind::Used),
            slice("mcp_tools", 0, proto::ContextKind::Used),
            slice("messages", total - 3_000, proto::ContextKind::Used),
            slice("autocompact_buffer", 33_000, proto::ContextKind::Buffer),
            slice("free_space", 200_000 - 33_000 - total, proto::ContextKind::Free),
            slice("later", 5, proto::ContextKind::Unknown),
        ],
        message_parts: vec![
            proto::ContextPart { name: "Tool results".into(), tokens: 20_000 },
            proto::ContextPart { name: "Images".into(), tokens: 0 },
        ],
    };
    let info = ContextInfo::from(usage(52_000, Some(167_000)));
    assert!((info.fraction - 0.26).abs() < 1e-6);
    assert_eq!(info.level, ContextLevel::Calm);
    // Only what takes room, and only known kinds.
    let used: Vec<_> = info.used.iter().map(|s| (s.id.as_str(), s.tokens)).collect();
    assert_eq!(used, [("system_prompt", 3_000), ("messages", 49_000)]);
    assert_eq!(info.message_parts.len(), 1);
    assert_eq!((info.buffer_tokens, info.free_tokens), (33_000, Some(115_000)));
    assert_eq!(info.auto_compact_at, Some(167_000));

    // Warm near auto-compaction, hot right before it.
    assert_eq!(ContextInfo::from(usage(130_000, Some(167_000))).level, ContextLevel::Warning);
    assert_eq!(ContextInfo::from(usage(152_000, Some(167_000))).level, ContextLevel::Danger);
    // Without it, against the window itself.
    assert_eq!(ContextInfo::from(usage(144_000, None)).level, ContextLevel::Calm);
    assert_eq!(ContextInfo::from(usage(160_000, None)).level, ContextLevel::Warning);
    // A window of zero doesn't divide by it.
    let empty = proto::ContextUsage {
        total_tokens: 0,
        max_tokens: 0,
        auto_compact_at: None,
        slices: vec![],
        message_parts: vec![],
    };
    let empty = ContextInfo::from(empty);
    assert_eq!(empty.fraction, 0.0);
    // No free slice: no free row, rather than "0 free".
    assert_eq!(empty.free_tokens, None);

    // An auto-compaction point of 0 is none: measured against the window.
    let zero = ContextInfo::from(usage(52_000, Some(0)));
    assert_eq!((zero.level, zero.auto_compact_at), (ContextLevel::Calm, None));
    // Slices too big to add up don't overflow.
    let huge = proto::ContextUsage {
        total_tokens: 1,
        max_tokens: 2,
        auto_compact_at: None,
        slices: vec![
            slice("autocompact_buffer", u64::MAX, proto::ContextKind::Buffer),
            slice("more", u64::MAX, proto::ContextKind::Buffer),
        ],
        message_parts: vec![],
    };
    assert_eq!(ContextInfo::from(huge).buffer_tokens, i64::MAX);
}

#[test]
fn new_thread_options_carry_auto_worktree_and_project_git() {
    let wire = proto::NewThread::from(NewThreadOptions {
        cwd: "/repo".into(),
        prompt: "Fix bug".into(),
        images: vec![],
        worktree: None,
        new_worktree: true,
        model: None,
        effort: None,
        mode: Some(PermissionMode::Auto),
        op: "op-1".into(),
        projectless: false,
        account: Some("work".into()),
        orchestrate: false,
    });
    assert_eq!(wire.account.as_deref(), Some("work"));
    assert_eq!(wire.role, None, "Orchestrate is off");
    assert!(wire.new_worktree);
    assert_eq!(wire.worktree, None);

    let git_project = ProjectInfo::from(proto::Project {
        path: "/repo".into(),
        name: "repo".into(),
        icon: None,
        threads: vec![],
        git: Some(true),
        projectless: false,
        orchestrate: None,
    });
    assert_eq!(git_project.git, Some(true));
    assert_eq!(git_project.orchestrate, None, "that computer can't give the role");
    for on in [true, false] {
        let project = proto::Project { orchestrate: Some(on), ..project_named("/repo") };
        assert_eq!(ProjectInfo::from(project).orchestrate, Some(on));
    }

    let plain_project = ProjectInfo::from(proto::Project {
        path: "/notes".into(),
        name: "notes".into(),
        icon: None,
        threads: vec![],
        git: Some(false),
        projectless: false,
        orchestrate: None,
    });
    assert_eq!(plain_project.git, Some(false));
    assert!(!plain_project.projectless);
}

#[test]
fn a_chat_with_no_project_goes_by_the_key_and_never_has_git() {
    // The request: no folder, no worktree, whatever the screen left in them
    // (a remembered worktree preference, the last project's folder).
    let wire = proto::NewThread::from(NewThreadOptions {
        cwd: "/repo".into(),
        prompt: "Plan a trip".into(),
        images: vec![],
        worktree: Some("topic".into()),
        new_worktree: true,
        model: None,
        effort: None,
        mode: None,
        op: "op-2".into(),
        projectless: true,
        account: None,
        orchestrate: false,
    });
    assert!(wire.projectless);
    assert_eq!(wire.cwd, "");
    assert_eq!(wire.worktree, None);
    assert!(!wire.new_worktree);

    // The group: keyed, and never git, even if a Mac said otherwise.
    let group = ProjectInfo::from(proto::Project {
        path: proto::PROJECTLESS_KEY.into(),
        name: "No project".into(),
        icon: None,
        threads: vec!["t-1".into()],
        git: Some(true),
        projectless: true,
        orchestrate: None,
    });
    assert!(group.projectless);
    assert_eq!(group.path, crate::projectless_key());
    assert_eq!(group.git, Some(false));
    // Its key alone marks it too.
    let keyed = ProjectInfo::from(proto::Project {
        path: proto::PROJECTLESS_KEY.into(),
        name: "No project".into(),
        icon: None,
        threads: vec![],
        git: None,
        projectless: false,
        orchestrate: None,
    });
    assert!(keyed.projectless && keyed.git == Some(false));
}

#[test]
fn threads_carry_their_worktree_status() {
    let status = |wire: Option<proto::WorktreeStatus>| {
        ThreadInfo::from(proto::ThreadSummary {
            branch: Some("feature".into()),
            worktree_status: wire,
            ..wire_summary()
        })
        .worktree_status
    };
    assert_eq!(status(Some(proto::WorktreeStatus::Fresh)), Some(WorktreeStatus::Fresh));
    assert_eq!(status(Some(proto::WorktreeStatus::Unmerged)), Some(WorktreeStatus::Unmerged));
    assert_eq!(status(Some(proto::WorktreeStatus::Merged)), Some(WorktreeStatus::Merged));
    // A state from a newer Mac, or none from an older one: unknown.
    assert_eq!(status(Some(proto::WorktreeStatus::Unknown)), None);
    assert_eq!(status(None), None);
}

fn model(value: &str, provider: &str, default: bool) -> proto::Model {
    proto::Model {
        value: value.into(),
        display_name: value.into(),
        description: String::new(),
        provider: provider.into(),
        effort_levels: Vec::new(),
        default,
        icon: None,
        group: None,
        modes: Vec::new(),
    }
}

fn account(id: &str, name: &str) -> proto::Account {
    proto::Account {
        id: id.into(),
        name: name.into(),
        initials: name[..1].into(),
        models: Vec::new(),
    }
}

/// A model's group reaches the phone, on each account's copy too; an older
/// Mac's has none.
#[test]
fn a_models_group_reaches_the_phone() {
    let routed =
        proto::Model { group: Some("OpenRouter".into()), ..model("hal.pi:or/m", "Pi", false) };
    let accounts = vec![proto::ProviderAccounts {
        provider: "hal.pi".into(),
        accounts: vec![account("work", "Work"), account("home", "Home")],
    }];
    let listed = models_by_account(vec![routed, model("hal.codex:gpt", "Codex", false)], accounts);
    let groups: Vec<_> = listed.iter().map(|m| m.group.as_deref()).collect();
    assert_eq!(groups, [Some("OpenRouter"), Some("OpenRouter"), None]);
}

/// A provider's modes reach the phone; one a newer Mac knows and this
/// build doesn't is left out; an older Mac's model says none (every mode).
#[test]
fn a_models_modes_reach_the_phone() {
    let pi = proto::Model {
        modes: vec![proto::PermissionMode::FullAccess, proto::PermissionMode::Unknown],
        ..model("hal.pi:or/m", "Pi", false)
    };
    let listed = models_by_account(vec![pi, model("hal.codex:gpt", "Codex", false)], Vec::new());
    let modes: Vec<_> = listed.iter().map(|m| m.modes.clone()).collect();
    assert_eq!(modes, [vec![PermissionMode::FullAccess], vec![]]);
}

/// A provider's icon name reaches the phone, a plugin's own too; an older
/// Mac's model names none (the picker draws `bot`).
#[test]
fn a_models_icon_reaches_the_phone() {
    let pi = proto::Model { icon: Some("hal.pi/pi".into()), ..model("hal.pi:or/m", "Pi", false) };
    let listed = models_by_account(vec![pi, model("hal.codex:gpt", "Codex", false)], Vec::new());
    let icons: Vec<_> = listed.iter().map(|m| m.icon.as_deref()).collect();
    assert_eq!(icons, [Some("hal.pi/pi"), None]);
}

#[test]
fn claude_models_are_listed_once_per_account_the_default_first() {
    let models =
        vec![model("hal.claude:opus", "Claude Code", true), model("hal.codex:gpt", "Codex", false)];
    let accounts = vec![account("work", "Work"), account("home", "Personal")];
    // An older Mac: Claude's list only.
    let old_mac = |accounts| proto::ProviderAccounts::catalog(accounts, Vec::new());
    let listed = models_by_account(models.clone(), old_mac(accounts));
    let rows: Vec<_> = listed
        .iter()
        .map(|m| (m.value.as_str(), m.account.as_ref().map(|a| a.name.as_str()), m.default))
        .collect();
    assert_eq!(
        rows,
        [
            ("hal.claude:opus", Some("Work"), true),
            ("hal.claude:opus", Some("Personal"), false),
            ("hal.codex:gpt", None, false),
        ]
    );
    // One account (or an older Mac): as listed.
    assert!(
        models_by_account(models.clone(), old_mac(Vec::new())).iter().all(|m| m.account.is_none())
    );

    // An account that lists its own models gets only those; one that
    // doesn't (not probed yet) gets all of Claude's.
    let mut models = models;
    models.insert(1, model("hal.claude:qwen3:8b", "Claude Code", false));
    let local =
        proto::Account { models: vec!["hal.claude:qwen3:8b".into()], ..account("local", "Local") };
    let listed = models_by_account(models, old_mac(vec![account("work", "Work"), local]));
    let rows: Vec<_> = listed
        .iter()
        .map(|m| (m.value.as_str(), m.account.as_ref().map(|a| a.name.as_str())))
        .collect();
    assert_eq!(
        rows,
        [
            ("hal.claude:opus", Some("Work")),
            ("hal.claude:qwen3:8b", Some("Work")),
            ("hal.claude:qwen3:8b", Some("Local")),
            ("hal.codex:gpt", None),
        ]
    );

    let info = ThreadInfo::from(proto::ThreadSummary {
        account: Some(account("home", "Personal")),
        ..wire_summary()
    });
    assert_eq!(info.account.map(|a| a.initials), Some("P".into()));
}

/// A newer Mac lists every provider's accounts: each provider's models
/// once per account of it, the same id under two providers as two
/// accounts, and a thread's account whatever its provider.
#[test]
fn every_providers_models_are_listed_per_account() {
    let models = vec![
        model("hal.claude:opus", "Claude Code", true),
        model("hal.codex:gpt", "Codex", false),
        model("hal.antigravity:gemini", "Antigravity", false),
    ];
    let catalog = vec![
        proto::ProviderAccounts {
            provider: "hal.claude".into(),
            accounts: vec![account("work", "Work"), account("home", "Personal")],
        },
        proto::ProviderAccounts {
            provider: "hal.codex".into(),
            accounts: vec![account("spare", "Spare"), account("work", "Codex work")],
        },
    ];
    // The catalog wins over the old list, which an older client reads.
    let catalog = proto::ProviderAccounts::catalog(vec![account("old", "Old")], catalog);
    let listed = models_by_account(models, catalog);
    let rows: Vec<_> = listed
        .iter()
        .map(|m| {
            let account = m.account.as_ref().map(|a| (a.id.as_str(), a.name.as_str()));
            (m.value.as_str(), account, m.default)
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("hal.claude:opus", Some(("work", "Work")), true),
            ("hal.claude:opus", Some(("home", "Personal")), false),
            ("hal.codex:gpt", Some(("spare", "Spare")), false),
            ("hal.codex:gpt", Some(("work", "Codex work")), false),
            ("hal.antigravity:gemini", None, false),
        ]
    );
    // Empty model list: nothing to list, whatever the accounts.
    let accounts = vec![proto::ProviderAccounts {
        provider: "hal.codex".into(),
        accounts: vec![account("a", "A"), account("b", "B")],
    }];
    assert!(models_by_account(Vec::new(), accounts).is_empty());

    // A Codex thread's account comes in the new field; an older Mac's
    // Claude one in the old.
    let codex = ThreadInfo::from(proto::ThreadSummary {
        provider_account: Some(account("work", "Codex work")),
        ..wire_summary()
    });
    assert_eq!(codex.account.map(|a| a.name), Some("Codex work".into()));
}

/// A divider notice (a move to another account or provider) keeps its flag,
/// and one from an older Mac, without the field, is a plain notice.
#[test]
fn a_divider_notice_reaches_the_app_as_one() {
    let item = |json: &str| -> proto::Item {
        serde_json::from_str(&format!(r#"{{"id":1,"ix":0,"kind":"notice",{json}}}"#)).unwrap()
    };
    let moved = item(r#""text":"Moved to Claude Code · Work","error":false,"divider":true"#);
    assert!(matches!(item_view(&moved, 0, &[], &[]).body,
        ItemBody::Notice { divider: true, ref text, .. } if text == "Moved to Claude Code · Work"));
    let old = item(r#""text":"Stopped","error":false"#);
    assert!(matches!(item_view(&old, 0, &[], &[]).body, ItemBody::Notice { divider: false, .. }));
}

/// A folder-gone notice carries the Mac's buttons, labelled as the Mac
/// labels them; a notice from an older Mac, or once a choice is made, has
/// none.
#[test]
fn a_folder_gone_notice_offers_the_macs_buttons() {
    let item = |json: &str| -> proto::Item {
        serde_json::from_str(&format!(
            r#"{{"id":1,"ix":0,"kind":"notice","text":"The worktree fix is gone.","error":true{json}}}"#
        ))
        .unwrap()
    };
    let offer = |item: &proto::Item| match item_view(item, 0, &[], &[]).body {
        ItemBody::Notice { folder_gone, .. } => folder_gone,
        other => panic!("{other:?}"),
    };
    let both = item(r#","folder_gone":{"recreate":"fix","continue_in":"/Users/me/app"}"#);
    assert_eq!(
        offer(&both),
        Some(FolderGoneView {
            recreate: Some("fix".into()),
            continue_in: Some("/Users/me/app".into()),
            continue_label: Some("Continue in main checkout".into()),
        })
    );
    // No worktree to make: the folder it would carry on in, by name.
    let long = "/Users/me/a-very-long-folder-name-that-will-not-fit-on-one-phone-line/";
    let elsewhere = item(&format!(r#","folder_gone":{{"continue_in":"{long}"}}"#));
    assert_eq!(
        offer(&elsewhere),
        Some(FolderGoneView {
            recreate: None,
            continue_in: Some(long.into()),
            continue_label: Some(
                "Continue in a-very-long-folder-name-that-will-not-fit-on-one-phone-line".into()
            ),
        })
    );
    let recreate_only = item(r#","folder_gone":{"recreate":"fix"}"#);
    assert_eq!(offer(&recreate_only).unwrap().continue_label, None);
    // An older Mac, or a choice already made.
    assert_eq!(offer(&item("")), None);
}

#[test]
fn a_cut_input_is_marked_from_the_items_meta() {
    let input = r#"{"command":"cat big"#;
    let item = |input_bytes: Option<u64>| proto::Item {
        id: 1,
        ix: 0,
        at: None,
        kind: proto::ItemKind::Tool(tool("Bash", input, "cat big")),
        meta: input_bytes.map(|input_bytes| {
            let tool = proto::ToolMeta { input_bytes, ..proto::ToolMeta::default() };
            Box::new(proto::ItemMeta { tool: Some(tool), ..proto::ItemMeta::default() })
        }),
    };
    let cut = |view: ItemView| match view.body {
        ItemBody::Tool { tool } => tool.input_truncated,
        _ => panic!("not a tool"),
    };
    assert!(cut(item_view(&item(Some(40_000)), 0, &[], &[])));
    assert!(!cut(item_view(&item(Some(input.len() as u64)), 0, &[], &[])));
    // An older Mac sends no meta: nothing says it was cut.
    assert!(!cut(item_view(&item(None), 0, &[], &[])));
}

#[test]
fn a_tool_row_reads_its_input_steps_and_report() {
    let meta = proto::ToolMeta {
        input_bytes: 40_000,
        sub_steps: 7,
        last_step: Some("Read a.rs".into()),
        ..proto::ToolMeta::default()
    };
    // A cut Edit isn't read: its source shows, marked cut.
    let cut = tool_view(&tool("Edit", r#"{"old_string": "a"#, ""), Some(&meta), &[]);
    assert!(cut.input_truncated);
    assert_eq!(cut.input_view, None);
    let edit = tool_view(&tool("Edit", r#"{"old_string": "a", "new_string": "b"}"#, ""), None, &[]);
    assert!(matches!(edit.input_view, Some(InputView::Lines { .. })));
    // An agent: its steps from the meta, its report without the frame.
    let mut agent = tool("Agent", r#"{"prompt": "look"}"#, "look");
    agent.output = Some(proto::ToolOutput {
        text: "The report follows:\n  Found **it**\nagentId: a1".into(),
        error: false,
        truncated: false,
    });
    let view = tool_view(&agent, Some(&meta), &[]);
    assert_eq!((view.steps, view.last_step.as_deref()), (7, Some("Read a.rs")));
    let report = view.output.unwrap().report.expect("a report");
    assert_eq!(report, markdown::parse("Found **it**"));
    // Cut short or failed: the text as it came.
    agent.output.as_mut().unwrap().truncated = true;
    assert_eq!(tool_view(&agent, None, &[]).output.unwrap().report, None);
}

fn project_named(path: &str) -> proto::Project {
    proto::Project {
        path: path.into(),
        name: path.into(),
        icon: None,
        threads: vec![],
        git: Some(true),
        projectless: false,
        orchestrate: None,
    }
}
