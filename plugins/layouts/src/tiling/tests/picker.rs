use super::*;

fn item(reference: &str, title: &str) -> CatalogItem {
    CatalogItem {
        plugin: "hal".into(),
        entry: CatalogEntry { reference: reference.into(), title: title.into(), icon: None, detail: None, busy: false, status: None },
    }
}

fn refs<'a>(rows: &[PickRow<'a>]) -> Vec<&'a str> {
    rows.iter()
        .map(|r| match r.pick {
            Pick::NewThread => "new",
            Pick::Item(i) => i.entry.reference.as_str(),
        })
        .collect()
}

#[test]
fn picker_lists_new_then_recent_then_panels_open_and_conversations() {
    let mut catalog: Vec<CatalogItem> = (0..40).map(|n| item(&format!("thread:t{n}"), &format!("Thread {n}"))).collect();
    catalog.push(item("panel:hal.composer/composer", "Composer"));
    catalog.push(item("panel:hal.files/files", "Files"));
    catalog.push(item("terminal:term-1", "zsh"));
    catalog.push(item("terminal:term-2", "zsh"));
    // Went to term-2, then t5, then Files; t3 is active.
    let recent: Vec<String> = ["panel:hal.files/files", "thread:t5", "terminal:term-2", "gone:x"].map(String::from).into();
    let rows = picker_items(&catalog, "", &recent, Some("thread:t3"));
    let all = refs(&rows);
    assert_eq!(&all[..5], ["new", "thread:t3", "panel:hal.files/files", "thread:t5", "terminal:term-2"]);
    assert_eq!(rows[1].section, Section::Recent);
    // Then what's left: the terminal, then 30 conversations (not the recent ones).
    assert_eq!(all[5], "terminal:term-1");
    assert_eq!(all[6], "thread:t0");
    assert_eq!(all.len(), 6 + SHOWN_CONVERSATIONS);
    assert!(!all[6..].contains(&"thread:t3") && !all[6..].contains(&"thread:t5"));
    // Searching looks through everything; recent wins a close call.
    assert_eq!(refs(&picker_items(&catalog, "thread 39", &recent, None))[0], "thread:t39");
    assert_eq!(refs(&picker_items(&catalog, "zsh", &recent, None))[..2], ["terminal:term-2", "terminal:term-1"]);
    assert_eq!(refs(&picker_items(&catalog, "new thr", &recent, None))[0], "new");
    assert!(picker_items(&catalog, "composer", &recent, None).is_empty());
}

#[test]
fn launchers_follow_new_thread_and_are_never_places() {
    let catalog = vec![
        item("thread:t1", "Thread 1"),
        item("terminal:term-1", "zsh"),
        item("terminal:new", "New terminal"),
        item("about:new", "New web page"),
    ];
    // Even if one was visited, it's listed as a launcher, not as recent.
    let recent: Vec<String> = ["about:new", "terminal:term-1"].map(String::from).into();
    let rows = picker_items(&catalog, "", &recent, None);
    assert_eq!(refs(&rows)[..4], ["new", "terminal:new", "about:new", "terminal:term-1"]);
    assert!(rows[..3].iter().all(|r| r.section == Section::Actions));
    assert_eq!(refs(&picker_items(&catalog, "web page", &recent, None))[0], "about:new");
    // A pane that showed one has no history of it.
    let mut pane = Pane::new(1, "about:new");
    pane.navigate("about:blank#1");
    assert!(pane.back.is_empty());
    assert!(is_launcher("terminal:new") && !is_launcher("terminal:term-1") && !is_launcher("new"));
}

#[test]
fn picker_rows_count_the_section_headings() {
    let catalog = vec![
        item("thread:a", "A"),
        item("thread:b", "B"),
        item("panel:hal.files/files", "Files"),
        item("terminal:t1", "zsh"),
    ];
    let recent = vec!["thread:b".to_owned()];
    let rows = picker_items(&catalog, "", &recent, None);
    assert_eq!(refs(&rows), ["new", "thread:b", "panel:hal.files/files", "terminal:t1", "thread:a"]);
    // New (no heading), Recent: [heading, B], Panels: [heading, Files],
    // Open: [heading, zsh], Conversations: [heading, A].
    assert_eq!((0..5).map(|ix| picker_row(&rows, ix, false)).collect::<Vec<_>>(), vec![0, 1, 3, 5, 7]);
    assert_eq!(picker_row(&rows, 3, true), 3);
}

#[test]
fn picker_fields_name_their_pane() {
    assert_eq!(picker_input(&filter_id(7)), Some(7));
    assert_eq!(picker_input("composer:abc"), None);
}

#[test]
fn titles_never_show_bare_ids() {
    let cx = Ctx { catalog: Vec::new(), recent: OnceCell::new(), active: OnceCell::new(), panes: 1, focused: 0, ghost: None, widths: Vec::new() };
    assert_eq!(cx.title("terminal:term-2"), "Terminal");
    assert_eq!(cx.title("file:/a/b/c.rs"), "c.rs");
    assert_eq!(cx.title("panel:hal.files/files"), "files");
    assert_eq!(cx.title("me.todo:42"), "todo");
}
