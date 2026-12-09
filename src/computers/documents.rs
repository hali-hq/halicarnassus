//! PDFs in other computers' threads (#579): a remote `hal call preview show`
//! of a PDF opens here as a local one does.
//!
//! Its computer sends a ref with the call ([`proto::Tool::documents`]); the
//! card hands the preview the handle `remote:<server>:document/<ref>`
//! ([`handle`]). The preview opens that handle as a page, and the host
//! fetches the PDF from its computer ([`proto::Request::Document`]), writes
//! it to a folder of its own under the data dir (WebKit reads a file) and
//! loads it there. The folder goes when the page closes.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

use hal_remote_client::Error;
use hal_remote_proto::{self as proto, Response};

use super::ids::qualify;

/// What a handle has after the server.
const DOCUMENT: &str = "document/";

/// The handle of PDF `document` on server `server`.
pub fn handle(server: &str, document: &proto::ImageRef) -> String {
    qualify(server, &format!("{DOCUMENT}{}", document.0))
}

/// (server, ref) of a handle.
fn parse(handle: &str) -> Option<(&str, &str)> {
    let rest = handle.strip_prefix(super::ids::PREFIX)?;
    let (server, inner) = rest.split_once(':')?;
    let document = inner.strip_prefix(DOCUMENT)?;
    (!server.is_empty() && !document.is_empty()).then_some((server, document))
}

/// Whether `url` (what a page was asked to open) is a remote PDF's handle.
pub fn is_handle(url: &str) -> bool {
    parse(url).is_some()
}

/// The folders written for open pages, by page.
static SAVED: Mutex<BTreeMap<u32, PathBuf>> = Mutex::new(BTreeMap::new());

/// Where every page's PDF is written.
fn base() -> PathBuf {
    crate::store::data_dir().join("remote-documents")
}

/// Fetch the PDF `handle` names into `plugin`'s page `page` (opened
/// blank): loaded once it's here, or the page says why it isn't.
#[cfg(target_os = "macos")]
pub fn open(plugin: &str, page: u32, handle: &str, cx: &mut gpui::App) {
    use crate::ui::webview;
    let Some((server, document)) = parse(handle) else {
        webview::fail(page, "That isn't a document.".into());
        return;
    };
    let (tx, rx) = futures::channel::oneshot::channel();
    let request = proto::Request::Document { document: proto::ImageRef(document.to_owned()) };
    let sent = cx.try_global::<super::Global_>().is_some_and(|g| {
        g.model.run_on(
            server,
            Box::new(move |s: &mut super::panels::Session| s.request(request, tx, None)),
        )
    });
    if !sent {
        webview::fail(page, "That computer isn't connected.".into());
        return;
    }
    let plugin = plugin.to_owned();
    let folder = base().join(page.to_string());
    cx.spawn(async move |cx| {
        let reply = rx.await.unwrap_or(Err(Error::Disconnected));
        let saved = (cx.background_executor())
            .spawn(async move { save(reply, &folder).map(|file| (folder, file)) })
            .await;
        cx.update(|_| match saved {
            Ok((folder, file)) => {
                let open = webview::is_open(&plugin, page);
                if keep(page, folder, open).is_some() {
                    return;
                }
                match url::Url::from_file_path(&file) {
                    Ok(url) => webview::navigate(&plugin, page, url.as_str()),
                    Err(()) => webview::fail(page, "Couldn't open the document.".into()),
                }
            }
            Err(err) => webview::fail(page, err),
        });
    })
    .detach();
}

/// What a page's folder holds: one PDF, always this name.
const FILE: &str = "document.pdf";

/// A PDF came for page `page` into `folder`: kept while the page is
/// `open` (until [`closed`]), else removed at once, off the main thread
/// (the page closed while it came): that removal's handle.
fn keep(page: u32, folder: PathBuf, open: bool) -> Option<std::thread::JoinHandle<()>> {
    if !open {
        return Some(remove(folder));
    }
    SAVED.lock().unwrap_or_else(PoisonError::into_inner).insert(page, folder);
    None
}

/// Remove the folders an earlier run left under `base` (it quit with a
/// page open). Blocks: at launch, off the main thread.
pub fn sweep(base: &Path) {
    // Nothing there is the usual case.
    std::fs::remove_dir_all(base).ok();
}

/// [`sweep`] this app's folder, off the main thread.
pub fn sweep_at_launch(cx: &gpui::App) {
    cx.background_executor().spawn(async { sweep(&base()) }).detach();
}

/// Write `reply`'s PDF to `folder`, once it's checked: no bigger than
/// [`proto::MAX_DOCUMENT_BYTES`]. Blocks: not on the main thread.
fn save(reply: Result<Response, Error>, folder: &Path) -> Result<PathBuf, String> {
    use base64::Engine as _;
    let data = match reply {
        Ok(Response::Document { data_base64 }) => data_base64,
        Ok(_) => return Err("That computer sent something else.".into()),
        Err(Error::NotConnected | Error::Disconnected | Error::Expired) => {
            return Err("That computer isn't connected.".into());
        }
        Err(err) => return Err(format!("Couldn't get the document: {err}")),
    };
    let most = usize::try_from(proto::MAX_DOCUMENT_BYTES / 3 * 4 + 4).unwrap_or(usize::MAX);
    if data.len() > most {
        return Err("That document is too big to open.".into());
    }
    let bytes = (base64::engine::general_purpose::STANDARD.decode(data.as_bytes()))
        .map_err(|err| format!("That computer sent a broken document: {err}"))?;
    std::fs::create_dir_all(folder).map_err(|err| format!("Couldn't save the document: {err}"))?;
    let file = folder.join(FILE);
    std::fs::write(&file, bytes).map_err(|err| format!("Couldn't save the document: {err}"))?;
    Ok(file)
}

/// Page `page` closed: its PDF goes, off the main thread.
pub fn closed(page: u32) -> Option<std::thread::JoinHandle<()>> {
    let folder = SAVED.lock().unwrap_or_else(PoisonError::into_inner).remove(&page)?;
    Some(remove(folder))
}

/// Remove `folder`, off the main thread.
fn remove(folder: PathBuf) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        std::fs::remove_dir_all(folder).ok();
    })
}

#[cfg(test)]
#[path = "documents_tests.rs"]
mod tests;
