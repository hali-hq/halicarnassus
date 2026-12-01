//! The expanded view's gallery: every diagram in the replies of the thread
//! a block was expanded from, in the order they were written, so ← and →
//! (and the strip of small drawings) step through them as `hal.preview`
//! steps through files.
//!
//! The blocks are found the way the host's markdown finds them (pulldown-cmark,
//! a closed fence, the info string's first word as the language), so each one
//! hashes to the same key as the panel mounted in its place.

use std::{
    collections::{HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    ops::Range,
};

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

/// The fence languages this plugin claims (see the manifest).
pub const LANGUAGES: [&str; 3] = ["mermaid", "vega-lite", "vegalite"];

/// A block: its language as written, and its source as the host hands it to
/// the fence panel.
pub type Block = (String, String);

/// A block in the gallery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slide {
    /// As the fence panel for it keys it ([`key_of`]).
    pub key: u64,
    pub lang: String,
    pub source: String,
}

/// What a block is known by: its language (any case) and source.
pub fn key_of(lang: &str, source: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    lang.to_ascii_lowercase().hash(&mut hasher);
    source.hash(&mut hasher);
    hasher.finish()
}

/// The gallery for block `key` among `blocks` (a thread's, in order): each
/// block once, at most `max` of them, centred on `key` where the ends allow.
/// Empty when `key` isn't among them.
pub fn around(blocks: Vec<Block>, key: u64, max: usize) -> Vec<Slide> {
    let mut seen = HashSet::new();
    let mut slides: Vec<Slide> = blocks
        .into_iter()
        .map(|(lang, source)| Slide { key: key_of(&lang, &source), lang, source })
        .filter(|s| seen.insert(s.key))
        .collect();
    let Some(ix) = slides.iter().position(|s| s.key == key) else {
        return Vec::new();
    };
    let keep = window(slides.len(), ix, max);
    slides.truncate(keep.end);
    slides.drain(..keep.start);
    slides
}

/// The closed fenced blocks in `markdown` in a language we draw, in order.
pub fn blocks(markdown: &str) -> Vec<Block> {
    // Cheap test first: most messages have no diagram.
    if !markdown.contains("```") && !markdown.contains("~~~") {
        return Vec::new();
    }
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut found = Vec::new();
    // (language, source so far, closed) for the block being read.
    let mut open: Option<(String, String, bool)> = None;
    for (event, range) in Parser::new_ext(markdown, options).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                let lang = info.split_whitespace().next().unwrap_or_default();
                if LANGUAGES.iter().any(|l| l.eq_ignore_ascii_case(lang)) {
                    let closed = fence_closed(markdown.get(range).unwrap_or_default());
                    open = Some((lang.to_owned(), String::new(), closed));
                }
            }
            Event::Text(text) => {
                if let Some((_, source, _)) = &mut open {
                    source.push_str(&text);
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((lang, mut source, closed)) = open.take() {
                    if source.ends_with('\n') {
                        source.pop();
                    }
                    if closed {
                        found.push((lang, source));
                    }
                }
            }
            _ => {}
        }
    }
    found
}

/// Whether a fenced block's text (fences included) has its closing fence, as
/// the host's markdown decides: a block still being written isn't drawn.
/// Keep in step with `fence_closed` in the host's `src/ui/markdown.rs`, or
/// blocks found here won't match the ones it mounts.
fn fence_closed(block: &str) -> bool {
    fn strip(line: &str) -> &str {
        line.trim_start_matches(|c: char| c == '>' || c.is_whitespace())
    }
    let mut lines = block.trim_end().lines();
    let Some(open) = lines.next().map(strip) else { return false };
    let Some(mark) = open.chars().next().filter(|c| matches!(c, '`' | '~')) else {
        return false;
    };
    let width = open.chars().take_while(|&c| c == mark).count();
    let Some(close) = lines.last().map(strip) else { return false };
    let run = close.chars().take_while(|&c| c == mark).count();
    run >= width && close.trim_start_matches(mark).trim().is_empty()
}

/// One thread's blocks, item by item, kept between openings so opening the
/// view again reads only the items that changed.
#[derive(Default)]
pub struct ThreadScan {
    thread: String,
    /// (item id, its revision, its blocks), in the thread's order.
    items: Vec<(u64, u64, Vec<Block>)>,
}

impl ThreadScan {
    /// Every block in `thread`, whose items are `items` as (id, revision) in
    /// order. `text` gives an item's markdown (None for items that aren't
    /// messages); it's asked only for items new or changed since last time.
    pub fn blocks(
        &mut self,
        thread: &str,
        items: impl IntoIterator<Item = (u64, u64)>,
        mut text: impl FnMut(u64) -> Option<String>,
    ) -> Vec<Block> {
        if self.thread != thread {
            thread.clone_into(&mut self.thread);
            self.items.clear();
        }
        let mut known: std::collections::HashMap<u64, (u64, Vec<Block>)> =
            self.items.drain(..).map(|(id, rev, blocks)| (id, (rev, blocks))).collect();
        self.items = items
            .into_iter()
            .map(|(id, rev)| {
                let blocks = match known.remove(&id) {
                    Some((known_rev, blocks)) if known_rev == rev => blocks,
                    _ => text(id).map(|t| blocks(&t)).unwrap_or_default(),
                };
                (id, rev, blocks)
            })
            .collect();
        self.items.iter().flat_map(|(_, _, blocks)| blocks.iter().cloned()).collect()
    }
}

/// The `fits` of `len` things to show around `current`: centred on it,
/// moved in from the ends so as many as fit show.
pub fn window(len: usize, current: usize, fits: usize) -> Range<usize> {
    let fits = fits.clamp(1, len.max(1));
    let start = current.saturating_sub(fits / 2).min(len.saturating_sub(fits));
    start..(start + fits).min(len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_closed_blocks_we_draw_in_order() {
        let md = "Intro\n\n```mermaid\nflowchart LR\n  A --> B\n```\n\n```rust\nfn x() {}\n```\n\n\
                  - a list\n\n  ```Vega-Lite title\n  {\"mark\": \"bar\"}\n  ```\n\n\
                  > ```mermaid\n> sequenceDiagram\n> A->>B: hi\n> ```\n";
        let found = blocks(md);
        assert_eq!(
            found,
            vec![
                ("mermaid".into(), "flowchart LR\n  A --> B".into()),
                ("Vega-Lite".into(), "{\"mark\": \"bar\"}".into()),
                ("mermaid".into(), "sequenceDiagram\nA->>B: hi".into()),
            ]
        );
    }

    #[test]
    fn skips_a_block_still_being_written() {
        assert!(blocks("```mermaid\nflowchart LR\n  A --> B\n").is_empty());
        assert!(blocks("no fences here").is_empty());
        assert_eq!(blocks("~~~~mermaid\nflowchart LR\n~~~~").len(), 1);
    }

    #[test]
    fn scan_reads_only_new_or_changed_items() {
        let mut scan = ThreadScan::default();
        let texts = |id: u64| match id {
            1 => Some("```mermaid\nflowchart LR\n  A\n```".to_owned()),
            2 => None,
            3 => Some("```vega-lite\n{}\n```\n```mermaid\nflowchart TD\n  B\n```".to_owned()),
            _ => Some(String::new()),
        };
        let mut asked = Vec::new();
        let first = scan.blocks("t", [(1, 1), (2, 1), (3, 1)], |id| {
            asked.push(id);
            texts(id)
        });
        assert_eq!(asked, vec![1, 2, 3]);
        assert_eq!(first.len(), 3);
        assert_eq!(first[0].1, "flowchart LR\n  A");

        asked.clear();
        let again = scan.blocks("t", [(1, 1), (2, 1), (3, 2), (4, 1)], |id| {
            asked.push(id);
            texts(id)
        });
        assert_eq!(asked, vec![3, 4]);
        assert_eq!(again, first);

        // Another thread starts over.
        asked.clear();
        scan.blocks("u", [(1, 1)], |id| {
            asked.push(id);
            texts(id)
        });
        assert_eq!(asked, vec![1]);
    }

    #[test]
    fn fence_closing_matches_the_hosts_cases() {
        // The cases of `a_fence_is_closed_once_its_closing_fence_is_written`
        // in the host's markdown.
        assert!(!fence_closed("```mermaid\nflowchart LR\n"));
        assert!(!fence_closed("```mermaid\nflowchart LR\n``"));
        assert!(fence_closed("```mermaid\nflowchart LR\n```"));
        assert!(fence_closed("```mermaid\nflowchart LR\n```\n"));
        assert!(fence_closed("````mermaid\nA\n`````"));
        assert!(!fence_closed("````mermaid\nA\n```"));
        assert!(fence_closed("~~~mermaid\nA\n~~~"));
        assert!(!fence_closed("~~~mermaid\nA\n```"));
        assert!(fence_closed("> ```mermaid\n> A\n> ```"));
        assert!(!fence_closed("```mermaid\nA\n``` trailing"));
    }

    fn block(n: usize) -> Block {
        ("mermaid".into(), format!("flowchart LR\n  N{n}"))
    }

    fn keys(slides: &[Slide]) -> Vec<u64> {
        slides.iter().map(|s| s.key).collect()
    }

    #[test]
    fn around_keeps_each_block_once_centred_on_the_clicked_one() {
        let all: Vec<Block> = (0..10).map(block).collect();
        let key = |n: usize| key_of(&block(n).0, &block(n).1);

        // Room for all: all, in order.
        assert_eq!(keys(&around(all.clone(), key(3), 48)), (0..10).map(key).collect::<Vec<_>>());
        // Capped: centred, or pushed in from an end.
        assert_eq!(keys(&around(all.clone(), key(5), 4)), (3..7).map(key).collect::<Vec<_>>());
        assert_eq!(keys(&around(all.clone(), key(0), 4)), (0..4).map(key).collect::<Vec<_>>());
        assert_eq!(keys(&around(all.clone(), key(9), 4)), (6..10).map(key).collect::<Vec<_>>());

        // A block written twice shows once, where it first appears; the
        // language's case doesn't make it another.
        let twice = vec![block(0), block(1), ("Mermaid".into(), block(0).1), block(2)];
        let slides = around(twice, key(2), 48);
        assert_eq!(keys(&slides), vec![key(0), key(1), key(2)]);
        assert_eq!(slides[0].lang, "mermaid");

        // Not there: nothing, so the caller shows the clicked one alone.
        assert!(around(all, 42, 48).is_empty());
        assert!(around(Vec::new(), key(0), 48).is_empty());
    }

    #[test]
    fn window_centres_on_current_and_keeps_full() {
        assert_eq!(window(0, 0, 5), 0..0);
        assert_eq!(window(3, 1, 10), 0..3);
        assert_eq!(window(10, 0, 4), 0..4);
        assert_eq!(window(10, 5, 4), 3..7);
        assert_eq!(window(10, 9, 4), 6..10);
        assert_eq!(window(10, 5, 0), 5..6);
    }
}
