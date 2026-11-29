//! Markdown parsed to a tree the apps draw natively (Compose, SwiftUI).
//!
//! Blocks nest (quotes, list items); inline text is flattened to runs of one
//! style ([`MdSpan`]), which is what both UI toolkits' styled strings take.

use hal_remote_proto::FenceClaim;
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// A block of markdown.
#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum MdBlock {
    Paragraph {
        spans: Vec<MdSpan>,
    },
    /// `level`: 1 to 6.
    Heading {
        level: u8,
        spans: Vec<MdSpan>,
    },
    /// A fenced or indented code block, without its last newline. `fence`:
    /// a plugin on the Mac draws it (the block is closed and the Mac's
    /// catalog claims its language): mount that view in its place, and show
    /// the code until it comes or if it goes.
    Code {
        language: Option<String>,
        code: String,
        fence: Option<FenceMount>,
    },
    Quote {
        blocks: Vec<MdBlock>,
    },
    /// `start`: the first number of an ordered list. (Not `List`: in the
    /// Kotlin bindings that would shadow `kotlin.collections.List`.)
    ItemList {
        ordered: bool,
        start: u64,
        items: Vec<MdListItem>,
    },
    Table {
        alignments: Vec<MdAlign>,
        header: Vec<MdCell>,
        rows: Vec<MdRow>,
    },
    Rule,
}

/// What to pass [`crate::HalClient::mount_view`] for a code block a plugin
/// draws.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct FenceMount {
    /// The reference: `panel:<plugin>/<panel>`.
    pub show: String,
    /// `{"lang": …, "source": …}`, as the Mac's markdown builds them.
    pub props: String,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct MdListItem {
    /// A task list item's checkbox, if it has one.
    pub checked: Option<bool>,
    pub blocks: Vec<MdBlock>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct MdRow {
    pub cells: Vec<MdCell>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct MdCell {
    pub spans: Vec<MdSpan>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum MdAlign {
    None,
    Left,
    Center,
    Right,
}

/// A run of text in one style.
#[derive(Clone, Debug, Default, PartialEq, uniffi::Record)]
pub struct MdSpan {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    /// Inline code.
    pub code: bool,
    /// Where it links to (a link, or an image drawn as its alt text):
    /// always `http://` or `https://`.
    pub link: Option<String>,
    /// A picture on the Mac it links to: an image ref for
    /// [`crate::HalClient::image`]. Tapping it opens the picture.
    pub image: Option<String>,
    /// In a plugin view's markdown: a link that isn't a web page, which the
    /// plugin handles. Tapping it fires this with
    /// [`crate::HalClient::view_action`].
    pub action: Option<String>,
}

impl MdSpan {
    fn same_style(&self, other: &MdSpan) -> bool {
        self.bold == other.bold
            && self.italic == other.italic
            && self.strike == other.strike
            && self.code == other.code
            && self.link == other.link
            && self.image == other.image
            && self.action == other.action
    }
}

/// [`parse_linking`] with no pictures and no fences.
#[cfg(test)]
pub fn parse(text: &str) -> Vec<MdBlock> {
    parse_linking(text, &[], &[])
}

/// Parse a reply's `text` (CommonMark with tables, strikethrough and task
/// lists). Links to the pictures the Mac found for them (`images`:
/// destination as markdown reads it, image ref) carry their refs; closed
/// code blocks in a language `fences` claims get a [`FenceMount`].
pub fn parse_linking(
    text: &str,
    images: &[(String, String)],
    fences: &[FenceClaim],
) -> Vec<MdBlock> {
    parse_with(text, Builder { images, fences, ..Builder::default() })
}

/// Parse a plugin view's markdown. `link_action`: its `link` handler's
/// action, which links that aren't web pages fire followed by their URL.
pub fn parse_for_view(text: &str, link_action: Option<&str>) -> Vec<MdBlock> {
    parse_with(text, Builder { link_action, ..Builder::default() })
}

fn parse_with(text: &str, mut builder: Builder<'_>) -> Vec<MdBlock> {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
        if let Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(_))) = &event {
            builder.closed = fence_closed(text.get(range).unwrap_or_default());
        }
        builder.event(event);
    }
    builder.finish()
}

/// Whether a fenced code block's source (fences included) has its closing
/// fence: a last line of the opening fence's character, at least as many.
/// Lines in a list or a quote keep their indent and `>`s, which are skipped.
/// As the Mac's markdown decides it.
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
    run >= width && close[run * mark.len_utf8()..].trim().is_empty()
}

/// The fence mount for a closed block in `language`, if `fences` claims it.
fn fence_mount(fences: &[FenceClaim], language: &str, code: &str) -> Option<FenceMount> {
    let claim = fences.iter().find(|f| f.language.eq_ignore_ascii_case(language))?;
    let props = serde_json::json!({ "lang": language, "source": code }).to_string();
    Some(FenceMount { show: claim.reference(), props })
}

/// What's being filled in, innermost last.
enum Open {
    Quote(Vec<MdBlock>),
    List { ordered: bool, start: u64, items: Vec<MdListItem> },
    Item(MdListItem),
    Table { alignments: Vec<MdAlign>, header: Vec<MdCell>, rows: Vec<MdRow> },
    Row(Vec<MdCell>),
}

#[derive(Default)]
struct Builder<'i> {
    /// The pictures links point to, by destination.
    images: &'i [(String, String)],
    /// Code block languages plugins draw.
    fences: &'i [FenceClaim],
    /// A plugin view's `link` handler action.
    link_action: Option<&'i str>,
    /// Whether the fenced block starting now is closed.
    closed: bool,
    root: Vec<MdBlock>,
    open: Vec<Open>,
    /// Inline text not yet in a block.
    spans: Vec<MdSpan>,
    /// The code block being read: its language, text and whether it's
    /// closed.
    code: Option<(Option<String>, String, bool)>,
    bold: u32,
    italic: u32,
    strike: u32,
    /// Open links' targets (`None` for one that isn't a web link), the
    /// pictures on the Mac they point to, and the actions they fire.
    links: Vec<(Option<String>, Option<String>, Option<String>)>,
    /// Quotes, lists and items opened past [`MAX_DEPTH`]: not nested, their
    /// content goes in the innermost one kept.
    skipped: usize,
}

/// How deep quotes and lists nest before deeper ones are flattened. Deep
/// trees would overflow the stack when dropped, sent over the FFI or drawn,
/// and `>>>>…` costs nothing to write.
const MAX_DEPTH: usize = 32;

impl Builder<'_> {
    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => match &mut self.code {
                Some((_, code, _)) => code.push_str(&text),
                None => self.text(&text, false),
            },
            Event::Code(text) => self.text(&text, true),
            Event::Html(text) | Event::InlineHtml(text) => self.text(&text, false),
            Event::SoftBreak => self.text(" ", false),
            Event::HardBreak => self.text("\n", false),
            Event::Rule => {
                self.flush();
                self.push(MdBlock::Rule);
            }
            Event::TaskListMarker(checked) => {
                if let Some(Open::Item(item)) = self.open.last_mut() {
                    item.checked = Some(checked);
                }
            }
            Event::FootnoteReference(_) | Event::InlineMath(_) | Event::DisplayMath(_) => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph | Tag::Heading { .. } => self.flush(),
            Tag::BlockQuote(_) => {
                self.flush();
                if self.too_deep() {
                    self.skipped += 1;
                } else {
                    self.open.push(Open::Quote(Vec::new()));
                }
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                let (language, closed) = match kind {
                    CodeBlockKind::Fenced(info) => {
                        (info.split_whitespace().next().map(str::to_owned), self.closed)
                    }
                    CodeBlockKind::Indented => (None, true),
                };
                self.code = Some((language, String::new(), closed));
            }
            Tag::List(_) if self.too_deep() => {
                self.flush();
                self.skipped += 1;
            }
            Tag::List(start) => {
                self.flush();
                self.open.push(Open::List {
                    ordered: start.is_some(),
                    start: start.unwrap_or(1),
                    items: Vec::new(),
                });
            }
            Tag::Item => {
                self.flush();
                // An item of a list that was kept is kept, so its content has a home.
                if self.skipped > 0 {
                    self.skipped += 1;
                } else {
                    self.open.push(Open::Item(MdListItem { checked: None, blocks: Vec::new() }));
                }
            }
            Tag::Table(alignments) => {
                self.flush();
                let alignments = alignments
                    .into_iter()
                    .map(|a| match a {
                        Alignment::None => MdAlign::None,
                        Alignment::Left => MdAlign::Left,
                        Alignment::Center => MdAlign::Center,
                        Alignment::Right => MdAlign::Right,
                    })
                    .collect();
                self.open.push(Open::Table { alignments, header: Vec::new(), rows: Vec::new() });
            }
            Tag::TableHead | Tag::TableRow => self.open.push(Open::Row(Vec::new())),
            Tag::TableCell => self.spans.clear(),
            Tag::Emphasis => self.italic += 1,
            Tag::Strong => self.bold += 1,
            Tag::Strikethrough => self.strike += 1,
            Tag::Link { ref dest_url, .. } | Tag::Image { ref dest_url, .. } => {
                let is_link = matches!(tag, Tag::Link { .. });
                // Only web links are tappable: a transcript mustn't carry
                // intent, pairing or file links. Others stay plain text,
                // unless the Mac sent the picture a link points to, or a
                // plugin view's `link` handler takes them (as on the Mac,
                // not the app's own `thread:` and `file:` references).
                let image =
                    self.images.iter().find(|(target, _)| **target == **dest_url).map(|(_, r)| r);
                let web = web_link(dest_url);
                let action = self
                    .link_action
                    .filter(|_| is_link && handled_link(dest_url, web.is_some()))
                    .map(|prefix| format!("{prefix}{dest_url}"));
                self.links.push((web, image.cloned(), action));
            }
            Tag::HtmlBlock
            | Tag::FootnoteDefinition(_)
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::Superscript
            | Tag::Subscript
            | Tag::MetadataBlock(_) => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::HtmlBlock => self.flush(),
            TagEnd::Heading(level) => {
                let spans = std::mem::take(&mut self.spans);
                if !spans.is_empty() {
                    self.push(MdBlock::Heading { level: heading_level(level), spans });
                }
            }
            TagEnd::BlockQuote(_) | TagEnd::List(_) | TagEnd::Item if self.skipped > 0 => {
                self.flush();
                self.skipped -= 1;
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                if let Some(Open::Quote(blocks)) = self.open.pop() {
                    self.push(MdBlock::Quote { blocks });
                }
            }
            TagEnd::CodeBlock => {
                if let Some((language, mut code, closed)) = self.code.take() {
                    if code.ends_with('\n') {
                        code.pop();
                    }
                    let fence = language
                        .as_deref()
                        .filter(|_| closed)
                        .and_then(|l| fence_mount(self.fences, l, &code));
                    self.push(MdBlock::Code { language, code, fence });
                }
            }
            TagEnd::List(_) => {
                self.flush();
                if let Some(Open::List { ordered, start, items }) = self.open.pop() {
                    self.push(MdBlock::ItemList { ordered, start, items });
                }
            }
            TagEnd::Item => {
                self.flush();
                if let Some(Open::Item(item)) = self.open.pop()
                    && let Some(Open::List { items, .. }) = self.open.last_mut()
                {
                    items.push(item);
                }
            }
            TagEnd::TableHead => {
                if let Some(Open::Row(cells)) = self.open.pop()
                    && let Some(Open::Table { header, .. }) = self.open.last_mut()
                {
                    *header = cells;
                }
            }
            TagEnd::TableRow => {
                if let Some(Open::Row(cells)) = self.open.pop()
                    && let Some(Open::Table { rows, .. }) = self.open.last_mut()
                {
                    rows.push(MdRow { cells });
                }
            }
            TagEnd::TableCell => {
                let spans = std::mem::take(&mut self.spans);
                if let Some(Open::Row(cells)) = self.open.last_mut() {
                    cells.push(MdCell { spans });
                }
            }
            TagEnd::Table => {
                if let Some(Open::Table { alignments, header, rows }) = self.open.pop() {
                    self.push(MdBlock::Table { alignments, header, rows });
                }
            }
            TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
            TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
            TagEnd::Link | TagEnd::Image => {
                self.links.pop();
            }
            TagEnd::FootnoteDefinition
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::MetadataBlock(_) => {}
        }
    }

    fn too_deep(&self) -> bool {
        self.skipped > 0 || self.open.len() >= MAX_DEPTH
    }

    /// Add inline text in the current style, joining it to the run before
    /// when that has the same style.
    fn text(&mut self, text: &str, code: bool) {
        if text.is_empty() {
            return;
        }
        let span = MdSpan {
            text: String::new(),
            bold: self.bold > 0,
            italic: self.italic > 0,
            strike: self.strike > 0,
            code,
            link: self.links.last().and_then(|(link, _, _)| link.clone()),
            image: self.links.last().and_then(|(_, image, _)| image.clone()),
            action: self.links.last().and_then(|(_, _, action)| action.clone()),
        };
        match self.spans.last_mut() {
            Some(last) if last.same_style(&span) => last.text.push_str(text),
            _ => self.spans.push(MdSpan { text: text.to_owned(), ..span }),
        }
    }

    /// Put loose inline text (a tight list item's, a paragraph's) in a
    /// paragraph of its own.
    fn flush(&mut self) {
        if self.spans.is_empty() {
            return;
        }
        let spans = std::mem::take(&mut self.spans);
        self.push(MdBlock::Paragraph { spans });
    }

    /// Add a finished block to whatever is open.
    fn push(&mut self, block: MdBlock) {
        match self.open.last_mut() {
            Some(Open::Quote(blocks)) => blocks.push(block),
            Some(Open::Item(item)) => item.blocks.push(block),
            // Blocks don't go straight in lists, tables or rows; markdown
            // that parses never puts them there.
            Some(Open::List { .. } | Open::Table { .. } | Open::Row(_)) | None => {
                self.root.push(block);
            }
        }
    }

    fn finish(mut self) -> Vec<MdBlock> {
        self.flush();
        if let Some((language, code, _)) = self.code.take() {
            self.push(MdBlock::Code { language, code, fence: None });
        }
        self.root
    }
}

/// Whether a link to `url` goes to a plugin's `link` handler: not a web
/// page, nor one of the app's own references.
fn handled_link(url: &str, web: bool) -> bool {
    let url = url.trim();
    !web && !url.is_empty() && !url.starts_with("thread:") && !url.starts_with("file:")
}

/// `url` if it's an `http(s)` link, else nothing.
fn web_link(url: &str) -> Option<String> {
    let lower = url.trim_start().get(..8).unwrap_or(url).to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://")).then(|| url.trim().to_owned())
}

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(text: &str) -> MdSpan {
        MdSpan { text: text.into(), ..MdSpan::default() }
    }

    #[test]
    fn paragraphs_merge_runs_of_one_style() {
        let blocks = parse("Hello *big* **bold** world\nnext `code` [link](https://x.y)");
        let MdBlock::Paragraph { spans } = &blocks[0] else { panic!("{blocks:?}") };
        let texts: Vec<_> = spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, ["Hello ", "big", " ", "bold", " world next ", "code", " ", "link"]);
        assert!(spans[1].italic && !spans[1].bold);
        assert!(spans[3].bold);
        assert!(spans[5].code);
        assert_eq!(spans[7].link.as_deref(), Some("https://x.y"));
    }

    #[test]
    fn nested_lists_and_quotes_keep_their_shape() {
        let blocks = parse("> quoted\n\n3. one\n   - inner\n4. two\n\n- [x] done\n- [ ] todo");
        assert_eq!(
            blocks[0],
            MdBlock::Quote { blocks: vec![MdBlock::Paragraph { spans: vec![plain("quoted")] }] }
        );
        let MdBlock::ItemList { ordered: true, start: 3, items } = &blocks[1] else {
            panic!("{blocks:?}")
        };
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].blocks[0], MdBlock::Paragraph { spans: vec![plain("one")] });
        let MdBlock::ItemList { ordered: false, items: inner, .. } = &items[0].blocks[1] else {
            panic!("{items:?}")
        };
        assert_eq!(inner[0].blocks, [MdBlock::Paragraph { spans: vec![plain("inner")] }]);
        let MdBlock::ItemList { items: tasks, .. } = &blocks[2] else { panic!("{blocks:?}") };
        assert_eq!(tasks[0].checked, Some(true));
        assert_eq!(tasks[1].checked, Some(false));
    }

    #[test]
    fn code_blocks_tables_headings_and_rules() {
        let blocks = parse(
            "# Title\n\n```rust title\nfn main() {}\n```\n\n| a | b |\n|:--|--:|\n| 1 | *2* |\n\n---",
        );
        assert_eq!(blocks[0], MdBlock::Heading { level: 1, spans: vec![plain("Title")] });
        assert_eq!(
            blocks[1],
            MdBlock::Code {
                language: Some("rust".into()),
                code: "fn main() {}".into(),
                fence: None
            }
        );
        let MdBlock::Table { alignments, header, rows } = &blocks[2] else { panic!("{blocks:?}") };
        assert_eq!(alignments, &[MdAlign::Left, MdAlign::Right]);
        assert_eq!(header[1].spans, [plain("b")]);
        assert!(rows[0].cells[1].spans[0].italic);
        assert_eq!(blocks[3], MdBlock::Rule);
    }

    fn depth(blocks: &[MdBlock]) -> usize {
        blocks
            .iter()
            .map(|b| match b {
                MdBlock::Quote { blocks } => 1 + depth(blocks),
                MdBlock::ItemList { items, .. } => {
                    1 + items.iter().map(|i| depth(&i.blocks)).max().unwrap_or(0)
                }
                _ => 0,
            })
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn deep_nesting_is_flattened_not_a_stack_overflow() {
        let quotes = parse(&format!("{} deep", ">".repeat(20_000)));
        assert!(depth(&quotes) <= MAX_DEPTH, "{}", depth(&quotes));
        let text = format!("{:?}", quotes);
        assert!(text.contains("deep"), "the text survives");
        let mut list = String::new();
        for level in 0..200 {
            list.push_str(&format!("{}- level {level}\n", "  ".repeat(level)));
        }
        let lists = parse(&list);
        assert!(depth(&lists) <= MAX_DEPTH + 1);
        assert!(format!("{lists:?}").contains("level 199"));
        let mixed = parse(&"> - ".repeat(5_000));
        assert!(depth(&mixed) <= MAX_DEPTH + 1);
    }

    #[test]
    fn links_to_pictures_the_mac_sent_carry_their_refs() {
        let images = [("/tmp/a.png".to_owned(), "f:1".to_owned())];
        let blocks =
            parse_linking("See [the shot](/tmp/a.png) or [other](/tmp/b.png).", &images, &[]);
        let MdBlock::Paragraph { spans } = &blocks[0] else { panic!() };
        let linked: Vec<_> = spans
            .iter()
            .map(|s| (s.text.as_str(), s.image.as_deref(), s.link.as_deref()))
            .collect();
        assert_eq!(
            linked,
            [("See ", None, None), ("the shot", Some("f:1"), None), (" or other.", None, None),]
        );
        // Without them, a file link is plain text, as before.
        let MdBlock::Paragraph { spans } = &parse("[the shot](/tmp/a.png)")[0] else { panic!() };
        assert_eq!(spans[0].image, None);
    }

    #[test]
    fn only_web_links_are_links() {
        let blocks = parse(
            "[a](https://x.y) [b](HTTP://x.y) [c](intent://evil#Intent;end) [d](halicarnassus://pair?x) [e](file:///etc) [f](javascript:alert(1))",
        );
        let MdBlock::Paragraph { spans } = &blocks[0] else { panic!() };
        let links: Vec<_> = spans.iter().filter_map(|s| s.link.as_deref()).collect();
        assert_eq!(links, ["https://x.y", "HTTP://x.y"]);
        assert!(spans.iter().any(|s| s.text.contains('c')), "the text stays");
    }

    #[test]
    fn streaming_text_parses_while_unfinished() {
        // A reply cut off mid-fence still shows its code so far.
        let blocks = parse("Look:\n\n```sh\ncargo te");
        assert_eq!(
            blocks[1],
            MdBlock::Code { language: Some("sh".into()), code: "cargo te".into(), fence: None }
        );
        assert!(parse("").is_empty());
    }

    #[test]
    fn closed_blocks_in_a_claimed_language_get_a_fence_as_on_the_mac() {
        let claims = [FenceClaim {
            language: "Mermaid".into(),
            plugin: "hal.diagrams".into(),
            panel: "fence".into(),
        }];
        let fence = |text: &str| -> Vec<bool> {
            fn walk(blocks: &[MdBlock], out: &mut Vec<bool>) {
                for b in blocks {
                    match b {
                        MdBlock::Code { fence, .. } => out.push(fence.is_some()),
                        MdBlock::Quote { blocks } => walk(blocks, out),
                        MdBlock::ItemList { items, .. } => {
                            items.iter().for_each(|i| walk(&i.blocks, out));
                        }
                        _ => {}
                    }
                }
            }
            let mut out = Vec::new();
            walk(&parse_linking(text, &[], &claims), &mut out);
            out
        };
        assert_eq!(fence("```mermaid\na\n```"), [true]);
        assert_eq!(fence("~~~~MERMAID\na\n~~~~~\n"), [true], "any case, tildes, longer close");
        assert_eq!(fence("- x\n\n  ```mermaid\n  a\n  ```\n"), [true], "in a list");
        assert_eq!(fence("> ```mermaid\n> a\n> ```"), [true], "in a quote");
        assert_eq!(fence("```mermaid\na\n``"), [false], "not closed yet");
        assert_eq!(fence("````mermaid\na\n```"), [false], "a shorter fence doesn't close it");
        assert_eq!(fence("```rust\na\n```"), [false], "nobody claims it");
        let blocks = parse_linking("```mermaid\ngraph \"x\"\n```", &[], &claims);
        let MdBlock::Code { fence: Some(mount), .. } = &blocks[0] else { panic!() };
        assert_eq!(mount.show, "panel:hal.diagrams/fence");
        let props: serde_json::Value = serde_json::from_str(&mount.props).unwrap();
        assert_eq!(props, serde_json::json!({"lang": "mermaid", "source": "graph \"x\""}));
    }
}
