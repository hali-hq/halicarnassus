//! The pictures shown by the transcript, in item order. Build the gallery
//! on click. The transcript already inspects every changed item to group its rows.
use std::collections::HashMap;

use hal_sdk::{Item, host};
use pulldown_cmark::{Event, Options, Parser, Tag};

use super::{parse_input, read_image};

#[derive(Default)]
pub(super) struct ThreadGallery {
    rows: HashMap<u64, Row>,
}

#[derive(Clone, Copy)]
pub(super) enum Target<'a> {
    Link(usize, &'a str),
    Thumbnail(usize),
}

enum Row {
    /// Parse linked destinations only if someone opens a picture.
    Markdown,
    Pictures(Vec<(usize, String)>),
}

impl ThreadGallery {
    pub(super) fn note(&mut self, thread: &str, id: u64, item: Option<&Item>) {
        // Another computer's markdown links and Read tool paths aren't files
        // on this one, so only memory-backed remote image handles attached to
        // user messages join the gallery.
        if hal_sdk::is_remote(thread) {
            match item {
                Some(Item::User((_, files))) if !files.is_empty() => {
                    let pics: Vec<(usize, String)> = files
                        .iter()
                        .enumerate()
                        .filter(|(_, f)| hal_sdk::is_remote(&f.path))
                        .map(|(i, f)| (i, f.path.clone()))
                        .collect();
                    if pics.is_empty() {
                        self.rows.remove(&id);
                    } else {
                        self.rows.insert(id, Row::Pictures(pics));
                    }
                }
                _ => {
                    self.rows.remove(&id);
                }
            }
            return;
        }
        let row = match item {
            Some(Item::Assistant((text, _)))
                if text.contains('/') && (text.contains(']') || text.contains('<')) =>
            {
                Some(Row::Markdown)
            }
            Some(Item::User((_, files))) if !files.is_empty() => Some(Row::Pictures(
                files.iter().enumerate().map(|(i, f)| (i, f.path.clone())).collect(),
            )),
            Some(Item::Tool(tool)) if tool.name == "Read" => {
                read_image(&tool.name, &parse_input(&tool.input), tool.output.as_ref())
                    .map(|path| Row::Pictures(vec![(0, path)]))
            }
            _ => None,
        };
        if let Some(row) = row {
            self.rows.insert(id, row);
        } else {
            self.rows.remove(&id);
        }
    }
}

impl super::Conversation {
    pub(super) fn preview_images(&mut self, thread: &str, item: u64, target: Target<'_>) -> bool {
        let mut paths = Vec::new();
        let mut selected = None;
        let items = host::thread_items(thread);
        let cache = self.cache_mut(thread);
        for key in items {
            cache.item_info(thread, &key);
            let Some(row) = cache.images.rows.get_mut(&key.id) else {
                continue;
            };
            if matches!(row, Row::Markdown) {
                let Some(Item::Assistant((text, _))) = host::thread_item(thread, key.id) else {
                    continue;
                };
                *row = Row::Pictures(linked_images(&text));
            }
            let Row::Pictures(pictures) = row else { continue };
            if key.id == item {
                let index = match target {
                    Target::Link(at, path) => {
                        pictures.iter().position(|(offset, p)| *offset == at && p == path)
                    }
                    Target::Thumbnail(n) => (n < pictures.len()).then_some(n),
                };
                selected = index.map(|n| paths.len() + n);
            }
            paths.extend(pictures.iter().map(|(_, p)| p.clone()));
        }
        let Some(index) = selected else { return false };
        let args: Vec<_> = std::iter::once(index.to_string()).chain(paths).collect();
        host::call_plugin("hal.preview", "show-at", &args);
        true
    }
}

pub(super) fn is_image(path: &str) -> bool {
    let ext = std::path::Path::new(path).extension().and_then(|e| e.to_str());
    ext.is_some_and(|ext| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "webp"
                | "bmp"
                | "ico"
                | "svg"
                | "heic"
                | "heif"
                | "tif"
                | "tiff"
                | "avif"
        )
    })
}

fn linked_images(text: &str) -> Vec<(usize, String)> {
    if !text.contains('/') {
        return Vec::new();
    }
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    Parser::new_ext(text, options)
        .into_offset_iter()
        .filter_map(|(event, range)| {
            let Event::Start(Tag::Link { dest_url, .. }) = event else { return None };
            let path = if dest_url.starts_with('/') && !dest_url.starts_with("//") {
                dest_url.into_string()
            } else if dest_url.get(..7)?.eq_ignore_ascii_case("file://") {
                url::Url::parse(&dest_url)
                    .ok()?
                    .to_file_path()
                    .ok()?
                    .into_os_string()
                    .into_string()
                    .ok()?
            } else {
                return None;
            };
            is_image(&path).then_some((range.start, path))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_links_follow_markdown_order() {
        assert_eq!(
            linked_images(
                "[A][first] `[ignore](/tmp/x.png)` [source](/src.rs) [B](/b.SVG) [web](https://site/c.jpg)\n\n[first]: file:///a%20b.png#board"
            ).into_iter().map(|(_,path)| path).collect::<Vec<_>>(),
            ["/a b.png", "/b.SVG"]
        );
    }
}
