use std::path::Path;

use gpui::App;
use hal_remote_client::Changes;

use super::*;
use crate::computers::mirror::{
    Mirror,
    tests::{A, info, patch, project, summary, synced},
};
use crate::computers::{Remotes, ServerState, ids::qualify};
use crate::plugins::{
    registry,
    runtime::{HostState, wit::hal::plugin::host::Host as _},
};
use crate::remote::convert::{self, Images};
use crate::thread::{Item, ItemKind};

const THREAD: &str = "t1";
const FOLDER: &str = "/srv/app";

/// A thread's stored item, as the server has it.
fn stored(kind: ItemKind) -> Item {
    Item { id: 1, kind, at: None, fork_from: None, message: None, git: None, turn_id: None }
}

fn reply(text: &str) -> Item {
    stored(ItemKind::Assistant { text: text.into(), streaming: false })
}

fn preview_call(args: &[&str], output: Option<(&str, bool)>) -> Item {
    let output = output
        .map(|(content, is_error)| crate::thread::ToolOutput { content: content.into(), is_error });
    let call = serde_json::json!({
        "id": "c1", "name": hal_call::TOOL, "input": {"args": args}, "output": output, "permission": null,
    });
    stored(ItemKind::Tool(serde_json::from_value(call).unwrap()))
}

/// `item` as the server sends it, with id `id`.
fn sent(item: &Item, id: u64) -> proto::Item {
    let mut out = convert::item(item, 0, Path::new(FOLDER), &mut Images::default());
    out.id = id;
    out
}

/// An app whose mirror has server A's thread `THREAD` in `FOLDER`, with
/// `items`.
fn app_with(items: Vec<proto::Item>) -> gpui::TestAppContext {
    app_in(ServerState::Connected, items)
}

/// [`app_with`], server A being in `state`.
fn app_in(state: ServerState, items: Vec<proto::Item>) -> gpui::TestAppContext {
    let app = registry::tests::bare_app();
    app.update(|cx| {
        let mut mirror = Mirror::default();
        mirror.set_servers(vec![info(A, state)]);
        mirror.apply(A, synced(vec![project(FOLDER, &[THREAD])], vec![summary(THREAD, FOLDER)]));
        let shown = [((A.to_owned(), THREAD.to_owned()), 1)].into_iter().collect();
        mirror.set_consumers(&shown);
        let len = items.len() as u64;
        mirror.apply(
            A,
            Changes { transcripts: vec![patch(THREAD, true, items, len)], ..Default::default() },
        );
        cx.set_global(Remotes { mirror, ..Remotes::default() });
    });
    app
}

fn meta(item: u64, cx: &mut App) -> Vec<(String, String)> {
    let mut host = HostState::new(Default::default(), cx as *mut App, None);
    host.plugin_id = "hal.conversation".into();
    host.source = Some((registry::Origin::Builtin, "conversation".into()));
    host.item_meta(qualify(A, THREAD), item)
}

fn handle_of(path: &str) -> String {
    let (image, _) = Images::stage_file(Path::new(path)).unwrap();
    images::handle(A, THREAD, &image)
}

#[test]
fn file_links_open_in_a_pane_that_computer_draws_with_their_line() {
    let origin = Origin::thread(&qualify(A, THREAD)).unwrap();
    let reference = origin.file_reference("/srv/app/src/main.rs:12").unwrap();
    let parsed = panels::parse(&reference).unwrap();
    assert_eq!(parsed.server, A);
    assert_eq!(parsed.reference, "file:/srv/app/src/main.rs:12");
    assert_eq!(parsed.context.thread.as_deref(), Some(THREAD));
    // Not another computer's thread: nowhere to open it.
    assert!(Origin::thread("5d2c-uuid").is_none());
    assert!(Origin::thread("remote:nothex:t1").is_none());
    // A malformed thread's links (an empty origin) open nothing.
    assert!(Origin::default().file_reference("/srv/a.rs").is_none());
}

#[test]
fn a_reply_keeps_the_pictures_its_computer_sent_for_its_links() {
    let text = "See [the shot](/srv/app/shot.png), [notes](/srv/app/notes.md) \
                and ![a chart](file:///srv/app/chart.jpg).";
    let app = app_with(vec![sent(&reply(text), 5)]);
    app.update(|cx| {
        let source = format!("transcript-images:{}|5", qualify(A, THREAD));
        let found = |target: &str, cx: &App| linked_picture(&source, target, cx);
        assert_eq!(found("/srv/app/shot.png", cx), Some(handle_of("/srv/app/shot.png")));
        assert_eq!(found("file:///srv/app/chart.jpg", cx), Some(handle_of("/srv/app/chart.jpg")));
        // Not a picture: it opens in that computer's file pane.
        assert_eq!(found("/srv/app/notes.md", cx), None);
        // Another item, another thread, a local thread, or malformed: none.
        let other = format!("transcript-images:{}|6", qualify(A, THREAD));
        assert_eq!(linked_picture(&other, "/srv/app/shot.png", cx), None);
        let local = "transcript-images:5d2c-uuid|5";
        assert_eq!(linked_picture(local, "/srv/app/shot.png", cx), None);
        assert_eq!(linked_picture("transcript-images:junk", "/srv/app/shot.png", cx), None);
    });
}

#[test]
fn a_preview_cards_pictures_are_the_ones_its_computer_sent() {
    let args = [
        "call",
        "preview",
        "show",
        "--title",
        "Report",
        "a.png",
        "--caption",
        "The PDF",
        "report.pdf",
        "/elsewhere/b.webp",
        "../up.png",
    ];
    let done = sent(&preview_call(&args, Some(("Showing 4 files", false))), 3);
    // An older computer, which serves no PDFs: it sends none.
    let mut older = done.clone();
    older.id = 4;
    let proto::ItemKind::Tool(tool) = &mut older.kind else { panic!("a tool") };
    tool.documents.clear();
    let app = app_with(vec![done, older]);
    let pictures = [
        (format!("{PICTURE_META}0"), handle_of("/srv/app/a.png")),
        (format!("{PICTURE_META}2"), handle_of("/elsewhere/b.webp")),
    ];
    app.update(|cx| {
        // The PDF it sent opens by its handle; the path with `..` has none.
        let mut found = meta(3, cx);
        found.sort();
        let (pdf, _) = Images::stage_document(Path::new("/srv/app/report.pdf")).unwrap();
        let mut expected = pictures.to_vec();
        expected
            .insert(1, (format!("{PICTURE_META}1"), crate::computers::documents::handle(A, &pdf)));
        assert_eq!(found, expected);
        // From the older computer the PDF has none, and its tile opens nothing.
        let mut found = meta(4, cx);
        found.sort();
        assert_eq!(found, pictures);
    });
}

#[test]
fn a_preview_card_opens_no_pdf_its_computer_didnt_send() {
    // Sent, but by a computer that names it another way, or not at all.
    let args = ["call", "preview", "show", "report.pdf"];
    let mut other = sent(&preview_call(&args, Some(("ok", false))), 1);
    let proto::ItemKind::Tool(tool) = &mut other.kind else { panic!("a tool") };
    tool.documents = vec![proto::ImageRef("d:0000000000000000".into())];
    let mut none = sent(&preview_call(&args, Some(("ok", false))), 2);
    let proto::ItemKind::Tool(tool) = &mut none.kind else { panic!("a tool") };
    tool.documents.clear();
    let app = app_with(vec![other, none]);
    app.update(|cx| {
        assert!(meta(1, cx).is_empty());
        assert!(meta(2, cx).is_empty());
    });
}

#[test]
fn a_preview_card_has_no_pictures_it_wasnt_sent() {
    let args = ["call", "preview", "show", "a.png"];
    // Failed, or still running: the server sends no pictures.
    let failed = sent(&preview_call(&args, Some(("No such file", true))), 1);
    let running = sent(&preview_call(&args, None), 2);
    // An older computer that named its pictures another way.
    let mut older = sent(&preview_call(&args, Some(("ok", false))), 3);
    let proto::ItemKind::Tool(tool) = &mut older.kind else { panic!("a tool") };
    tool.images = vec![proto::ImageRef("a.png".into())];
    // Its input cut short: not read, so nothing is guessed.
    let mut cut = sent(&preview_call(&args, Some(("ok", false))), 4);
    let proto::ItemKind::Tool(tool) = &mut cut.kind else { panic!("a tool") };
    tool.input.truncate(10);
    let app = app_with(vec![failed, running, older, cut]);
    app.update(|cx| {
        for item in 1..=4 {
            assert!(meta(item, cx).is_empty(), "item {item}");
        }
    });
}

#[test]
fn a_file_link_clicked_while_its_computer_is_offline_opens_a_pane_that_says_so() {
    let app = app_in(ServerState::Offline, Vec::new());
    app.update(|cx| {
        let origin = Origin::thread(&qualify(A, THREAD)).unwrap();
        let reference = origin.file_reference("/srv/app/notes.txt:3").unwrap();
        // The pane for it is that computer's, and says why it shows nothing.
        let parsed = panels::parse(&reference).unwrap();
        let why = panels::unavailable(&parsed.server, cx).unwrap();
        assert!(why.ends_with("is offline."), "{why}");
    });
}
