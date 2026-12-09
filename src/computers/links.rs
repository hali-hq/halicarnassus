//! File links and pictures in what another computer shows (a remote
//! thread's replies and messages, a remote panel's markdown): they name
//! files on that computer, so they open there, never here.
//!
//! - A file link opens in a pane that computer draws
//!   (`remote:<server>:file:<path>`, as a remote panel's own file links do),
//!   with its line, if the link has one. Offline, the pane says so.
//! - A link in a reply to a picture the server sent with it
//!   (`proto::LinkedImage`) opens that picture in the preview, from memory
//!   (`images.rs`).
//! - A `hal call preview show` card draws the pictures the server sent
//!   with the call ([`preview_pictures`]).

use gpui::App;
use hal_remote_proto as proto;

use super::{ids, images, panels};

/// What the markdown names a picture with in a remote thread's transcript:
/// `transcript-images:<thread>|<item>` (`hal.conversation`'s node id).
const TRANSCRIPT_IMAGES: &str = "transcript-images:";

/// Where links in some markdown point: another computer, and where there
/// it's shown (a thread, a panel's context).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Origin {
    pub server: String,
    pub context: panels::RemoteProps,
}

impl Origin {
    /// For remote thread `thread` (qualified): its computer, the thread as
    /// that computer names it.
    pub fn thread(thread: &str) -> Option<Self> {
        let remote = ids::remote(thread)?;
        let context =
            panels::RemoteProps { thread: Some(remote.id.to_owned()), ..Default::default() };
        Some(Origin { server: remote.server.to_owned(), context })
    }

    /// The pane reference that shows file `path` (with a `:line` after it,
    /// if the link had one) on that computer.
    pub fn file_reference(&self, path: &str) -> Option<String> {
        panels::qualify_reference(&self.server, &self.context, &format!("file:{path}"))
    }
}

/// A click on a link to file `path` on `origin`'s computer (`link` as
/// written; `image_source` the markdown's, for a reply's pictures): a
/// picture the server sent with the reply opens in the preview, anything
/// else in a pane that computer draws.
pub fn open_file(
    origin: &Origin,
    path: &str,
    link: &str,
    image_source: Option<&str>,
    cx: &mut App,
) {
    use crate::plugins::registry;
    if let Some(handle) = image_source.and_then(|source| linked_picture(source, link, cx))
        && registry::instance("hal.preview", cx).is_some()
    {
        let shown = registry::call_method(
            "hal.preview",
            "preview-link",
            &[handle],
            &registry::host_caller(),
            cx,
        );
        if shown.as_deref() == Ok("shown") {
            return;
        }
    }
    if let Some(reference) = origin.file_reference(path) {
        registry::open_in_tab(reference, "hal", cx);
    }
}

/// The handle of the picture the reply `image_source` names
/// (`transcript-images:<thread>|<item>`) links to as `target`, if its
/// computer sent it.
pub fn linked_picture(image_source: &str, target: &str, cx: &App) -> Option<String> {
    let (thread, item) = image_source.strip_prefix(TRANSCRIPT_IMAGES)?.rsplit_once('|')?;
    let remote = ids::remote(thread)?;
    let item = super::mirror(cx)?.transcript(remote)?.item(item.parse().ok()?)?;
    linked_in(remote, item, target)
}

/// [`linked_picture`] in `item`, an item of remote thread `thread`.
fn linked_in(thread: ids::Remote, item: &proto::Item, target: &str) -> Option<String> {
    let proto::ItemKind::Assistant { images: linked, .. } = &item.kind else { return None };
    let found = linked.iter().find(|l| l.target == target)?;
    Some(images::handle(thread.server, thread.id, &found.image))
}

/// The handles of the pictures a finished `hal call preview show` of
/// remote thread `thread` (whose folder there is `cwd`) showed, by their
/// place among the call's files (`hal_call::preview_show`'s): what its card
/// draws. Only those its computer sent with the item: a PDF (or a picture
/// an older computer names another way) has none, and its card shows its
/// name instead.
///
/// A PDF it sent ([`proto::Tool::documents`]: only a computer that serves
/// them, [`proto::Feature::Documents`], sends any) has the handle the
/// preview opens it by ([`super::documents::handle`]).
pub fn preview_pictures(
    thread: ids::Remote,
    tool: &proto::Tool,
    cwd: &str,
) -> Vec<(usize, String)> {
    if (tool.images.is_empty() && tool.documents.is_empty()) || tool.name != hal_call::TOOL {
        return Vec::new();
    }
    let Ok(input) = serde_json::from_str::<serde_json::Value>(&tool.input) else {
        return Vec::new();
    };
    let words: Vec<String> = (input.get("args").and_then(serde_json::Value::as_array))
        .into_iter()
        .flatten()
        .map(|a| a.as_str().map_or_else(|| a.to_string(), str::to_owned))
        .collect();
    let [call, plugin, method, rest @ ..] = words.as_slice() else { return Vec::new() };
    if call != "call" || !hal_call::is_preview(plugin) {
        return Vec::new();
    }
    let Ok(show) = hal_call::preview_show(method, rest) else { return Vec::new() };
    let cwd = std::path::Path::new(cwd);
    show.files
        .iter()
        .enumerate()
        .filter_map(|(ix, file)| {
            use crate::remote::convert::Images;
            let path = cwd.join(file.path.trim());
            if let Some((image, _)) = Images::stage_file(&path) {
                return (tool.images.contains(&image))
                    .then(|| (ix, images::handle(thread.server, thread.id, &image)));
            }
            let (document, _) = Images::stage_document(&path)?;
            (tool.documents)
                .contains(&document)
                .then(|| (ix, super::documents::handle(thread.server, &document)))
        })
        .collect()
}

/// What `routing::meta` gives a preview call's card: `<PICTURE_META><n>`,
/// the handle of the picture of the call's file `n`.
pub use hal_call::PICTURE_META;

#[cfg(test)]
#[path = "links_tests.rs"]
mod tests;
