//! Read Markdown off the UI thread. The host draws its native Markdown nodes,
//! with the open file as the base for links and pictures.
use std::collections::BTreeMap;

use hal_sdk::{json::Persist, *};

// The source view is virtualized. A preview lays out its entire document.
pub(super) const MAX_BYTES: u32 = 256 * 1024;

pub(super) fn is_markdown(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["md", "markdown"].iter().any(|ext| e.eq_ignore_ascii_case(ext)))
}

#[derive(Default)]
struct Reply {
    request: String,
    source: String,
    error: Option<String>,
}
persist!(Reply { request, source, error });

#[derive(Default)]
pub(super) struct Reader;

impl Worker for Reader {
    fn message(&mut self, _: &str, message: String) {
        let Some((request, path)) = message.split_once('\n') else { return };
        let loaded = host::read_file_range(path, 0, MAX_BYTES + 1).and_then(|bytes| {
            if bytes.len() > MAX_BYTES as usize {
                return Err("File is too large for preview.".into());
            }
            String::from_utf8(bytes)
                .map_err(|err| format!("Preview requires UTF-8 text ({})", err.utf8_error()))
        });
        let mut reply = Reply { request: request.into(), ..Default::default() };
        match loaded {
            Ok(source) => reply.source = source,
            Err(error) => reply.error = Some(error),
        }
        worker::emit(&reply.to_json().to_string());
    }
}

enum Page {
    Loading(String),
    Ready(String),
    Error(String),
}

#[derive(Default)]
pub(super) struct Previews {
    pages: BTreeMap<u32, Page>,
    next: u64,
}

impl Previews {
    pub fn forget(&mut self, handle: u32) {
        self.pages.remove(&handle);
    }

    pub fn received(&mut self, message: &str) {
        let Some(reply) = json::Value::parse(message).as_ref().and_then(Reply::from_json) else {
            return;
        };
        if let Some(page) = self
            .pages
            .values_mut()
            .find(|page| matches!(page, Page::Loading(id) if id == &reply.request))
        {
            *page = match reply.error {
                Some(e) => Page::Error(e),
                None => Page::Ready(reply.source),
            };
        }
    }

    pub fn failed(&mut self, error: &str) {
        for page in self.pages.values_mut() {
            if matches!(page, Page::Loading(_)) {
                *page = Page::Error(error.to_owned())
            }
        }
    }

    pub fn render(&mut self, view: u64, handle: u32, path: &str) -> El {
        let page = self.pages.entry(handle).or_insert_with(|| {
            // The text index follows size and inode. Also notice same-size edits.
            if let Err(error) = host::watch(path, true) {
                host::log(&error);
            }
            self.next += 1;
            let request = self.next.to_string();
            match worker::post("markdown", &format!("{request}\n{path}")) {
                Ok(()) => Page::Loading(request),
                Err(e) => Page::Error(e),
            }
        });
        let source = match page {
            Page::Loading(_) => return super::notice("Loading preview…", None),
            Page::Error(e) => return super::notice(e, Some(("View source", "toggle-markdown"))),
            Page::Ready(source) => source,
        };
        div()
            .id(format!("markdown:{view}:{handle}"))
            .flex_1()
            .min_h_0()
            .scroll_y()
            .child(div().px(18.).py(14.).child(markdown(source.as_str())))
    }
}
