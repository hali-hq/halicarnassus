//! Markdown parsed to a tree the apps draw natively (Compose, SwiftUI).
//!
//! Blocks nest (quotes, list items); inline text is flattened to runs of one
//! style ([`MdSpan`]), which is what both UI toolkits' styled strings take.
//!
//! Markdown written for the web ([`parse_web`]) also draws the HTML GitHub
//! allows, as the Mac does (see [`html`]); elsewhere HTML is text.

mod html;

use hal_remote_proto::FenceClaim;
use pulldown_cmark::{
    Alignment, CodeBlockKind, Event, HeadingLevel, LinkType, Options, Parser, Tag, TagEnd,
};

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
    /// `<details>` in web markdown: `summary` (empty without a
    /// `<summary>`) on a row that folds `blocks` away, folded unless `open`.
    Details {
        summary: Vec<MdSpan>,
        blocks: Vec<MdBlock>,
        open: bool,
    },
}

/// A web picture in web markdown (`<img>`, `![](https://…)`), drawn in its
/// span's place: a review bot's badge in a line of text, a screenshot on a
/// line of its own. Its span's text is its alt text, shown while it loads,
/// if it can't, or when `image` is missing.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct MdPicture {
    /// The ref the Mac serves it under, for [`crate::HalClient::image`].
    /// None from an older Mac, or past the Mac's limit.
    pub image: Option<String>,
    /// Its `width` and `height` in px (dp on the phone), when the HTML
    /// gives them. With neither, draw it at its own size, no wider than the
    /// line; in a line of text, as tall as the text.
    pub width: Option<f32>,
    pub height: Option<f32>,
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
    /// Smaller text: `<sub>`, `<sup>` and `<small>` in web markdown.
    pub small: bool,
    /// A picture drawn in place of `text` (see [`MdPicture`]).
    pub picture: Option<MdPicture>,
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
        // A picture is a span of its own.
        self.picture.is_none()
            && other.picture.is_none()
            && self.small == other.small
            && self.bold == other.bold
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

/// Parse a plugin view's markdown written for the web (a GitHub comment),
/// as the Mac's `Document::for_web` reads it: its HTML is drawn (folding
/// `<details>`, `<br>`, styles, links, pictures), and its web pictures are
/// [`MdPicture`]s, with the refs in `pictures` (URL as written, image ref).
/// `link_action` as for [`parse_for_view`].
pub fn parse_web(
    text: &str,
    link_action: Option<&str>,
    pictures: &[(String, String)],
) -> Vec<MdBlock> {
    parse_with(text, Builder { link_action, web: true, pictures, ..Builder::default() })
}

fn parse_with(text: &str, mut builder: Builder<'_>) -> Vec<MdBlock> {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut parser = Parser::new_ext(text, options).into_offset_iter();
    while let Some((event, range)) = parser.next() {
        match event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(_))) => {
                builder.closed = fence_closed(text.get(range).unwrap_or_default());
                builder.event(event);
            }
            // A block of HTML is read whole, as the Mac does: its tags
            // span its lines.
            Event::Start(Tag::HtmlBlock) if builder.web => {
                let mut raw = String::new();
                for (part, _) in parser.by_ref() {
                    match part {
                        Event::End(TagEnd::HtmlBlock) => break,
                        Event::Html(text) => raw.push_str(&text),
                        _ => {}
                    }
                }
                builder.html(&raw);
                builder.flush();
            }
            Event::Html(raw) | Event::InlineHtml(raw) if builder.web => builder.html(&raw),
            event => builder.event(event),
        }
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
    List {
        ordered: bool,
        start: u64,
        items: Vec<MdListItem>,
    },
    Item(MdListItem),
    Table {
        alignments: Vec<MdAlign>,
        header: Vec<MdCell>,
        rows: Vec<MdRow>,
    },
    Row(Vec<MdCell>),
    /// An HTML `<details>`: its `<summary>`, once read.
    Details {
        summary: Option<Vec<MdSpan>>,
        blocks: Vec<MdBlock>,
        open: bool,
    },
    /// A `<summary>` being read, directly in a [`Open::Details`].
    Summary(Vec<MdBlock>),
}

#[derive(Default)]
struct Builder<'i> {
    /// The pictures links point to, by destination.
    images: &'i [(String, String)],
    /// Code block languages plugins draw.
    fences: &'i [FenceClaim],
    /// A plugin view's `link` handler action.
    link_action: Option<&'i str>,
    /// Markdown written for the web: HTML is drawn, web pictures are
    /// pictures.
    web: bool,
    /// The refs of its web pictures, by URL as written.
    pictures: &'i [(String, String)],
    /// A web picture's `![…]` being read: its URL, and its alt text so far.
    alt: Option<(String, String)>,
    /// Pictures inside that alt text, read as text.
    alt_nested: u32,
    /// `<details>` opened past [`MAX_DEPTH`] (or in a table), not yet
    /// closed: their content goes in what's around them.
    details_skipped: usize,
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
    /// Open `<code>` and `<sub>`-like tags.
    code_tags: u32,
    small: u32,
    /// Open `<pre>`s: their text keeps its white space.
    pre: u32,
    /// Open HTML `<a>`s: only these does `</a>` close, not a markdown link.
    html_links: u32,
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
            Tag::Image { .. } if self.alt.is_some() => self.alt_nested += 1,
            Tag::Image { ref dest_url, .. } if self.web && is_web(dest_url) => {
                self.alt = Some((dest_url.to_string(), String::new()));
            }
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
            TagEnd::Heading(level) => self.heading(heading_level(level)),
            TagEnd::BlockQuote(_) | TagEnd::List(_) | TagEnd::Item if self.skipped > 0 => {
                self.flush();
                self.skipped -= 1;
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.close_html();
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
                self.close_html();
                if let Some(Open::List { ordered, start, items }) = self.open.pop() {
                    self.push(MdBlock::ItemList { ordered, start, items });
                }
            }
            TagEnd::Item => {
                self.flush();
                self.close_html();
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
            TagEnd::Image if self.alt_nested > 0 => self.alt_nested -= 1,
            TagEnd::Image if self.alt.is_some() => {
                if let Some((url, alt)) = self.alt.take() {
                    self.picture(&url, alt, None, None);
                }
            }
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

    /// An empty span in the current style.
    fn span(&self, code: bool) -> MdSpan {
        MdSpan {
            text: String::new(),
            bold: self.bold > 0,
            italic: self.italic > 0,
            strike: self.strike > 0,
            code: code || self.code_tags > 0,
            small: self.small > 0,
            picture: None,
            link: self.links.last().and_then(|(link, _, _)| link.clone()),
            image: self.links.last().and_then(|(_, image, _)| image.clone()),
            action: self.links.last().and_then(|(_, _, action)| action.clone()),
        }
    }

    /// Add inline text in the current style, joining it to the run before
    /// when that has the same style. In a web picture's `![…]`, it's the
    /// picture's alt text.
    fn text(&mut self, text: &str, code: bool) {
        if text.is_empty() {
            return;
        }
        if let Some((_, alt)) = &mut self.alt {
            alt.push_str(text);
            return;
        }
        let span = self.span(code);
        match self.spans.last_mut() {
            Some(last) if last.same_style(&span) => last.text.push_str(text),
            _ => self.spans.push(MdSpan { text: text.to_owned(), ..span }),
        }
    }

    /// A picture at `src`, with its `alt` text: a [`MdPicture`] if it's on
    /// the web, else its alt text, as the Mac draws it in web markdown.
    fn picture(&mut self, src: &str, alt: String, width: Option<f32>, height: Option<f32>) {
        if !is_web(src) {
            self.text(&alt, false);
            return;
        }
        let image = self.pictures.iter().find(|(url, _)| url == src).map(|(_, r)| r.clone());
        let span = MdSpan {
            text: alt,
            picture: Some(MdPicture { image, width, height }),
            ..self.span(false)
        };
        self.spans.push(span);
    }

    /// Put loose inline text (a tight list item's, a paragraph's) in a
    /// paragraph of its own. Only white space (between HTML tags) is
    /// dropped.
    fn flush(&mut self) {
        if blank(&self.spans) {
            self.spans.clear();
            return;
        }
        let spans = std::mem::take(&mut self.spans);
        self.push(MdBlock::Paragraph { spans });
    }

    /// End a heading: the text since it started.
    fn heading(&mut self, level: u8) {
        let spans = std::mem::take(&mut self.spans);
        if !blank(&spans) {
            self.push(MdBlock::Heading { level, spans });
        }
    }

    /// The HTML pulldown found (see [`parse_web`]).
    fn html(&mut self, raw: &str) {
        for item in html::translate(raw) {
            self.html_item(item);
        }
    }

    fn html_item(&mut self, item: html::Item) {
        use html::Item;
        // A table cell's text is all it has: blocks can't go in it.
        let in_row = matches!(self.open.last(), Some(Open::Row(_)));
        match item {
            Item::Text(text) => self.html_text(&text),
            Item::Break => self.text("\n", false),
            Item::Style(style, on) => {
                let count = match style {
                    html::Style::Bold => &mut self.bold,
                    html::Style::Italic => &mut self.italic,
                    html::Style::Strike => &mut self.strike,
                    html::Style::Code => &mut self.code_tags,
                    html::Style::Small => &mut self.small,
                };
                *count = if on { count.saturating_add(1) } else { count.saturating_sub(1) };
            }
            Item::LinkStart(href) => {
                self.html_links += 1;
                self.start(Tag::Link {
                    link_type: LinkType::Inline,
                    dest_url: href.into(),
                    title: "".into(),
                    id: "".into(),
                });
            }
            Item::LinkEnd if self.html_links > 0 => {
                self.html_links -= 1;
                self.links.pop();
            }
            // A stray `</a>`.
            Item::LinkEnd => {}
            Item::Pre(open) if in_row => {
                self.pre = if open { self.pre + 1 } else { self.pre.saturating_sub(1) };
            }
            Item::Pre(true) => {
                self.flush();
                self.pre += 1;
            }
            // A stray `</pre>` (none open) closes nothing.
            Item::Pre(false) if self.pre == 0 => {}
            Item::Pre(false) => {
                self.pre -= 1;
                let spans = std::mem::take(&mut self.spans);
                let code: String = spans.iter().map(|s| s.text.as_str()).collect();
                // As in a browser, a newline right after `<pre>` isn't shown.
                let code = code.strip_prefix('\n').unwrap_or(&code).trim_end_matches('\n');
                if !code.trim().is_empty() {
                    self.push(MdBlock::Code { language: None, code: code.to_owned(), fence: None });
                }
            }
            Item::Picture { src, alt, width, height } => self.picture(&src, alt, width, height),
            Item::Details { .. } if in_row || self.too_deep() => {
                self.html_text(" ");
                self.details_skipped += 1;
            }
            Item::DetailsEnd if self.details_skipped > 0 => {
                self.html_text(" ");
                self.details_skipped -= 1;
            }
            Item::Rule
            | Item::Block
            | Item::Heading(..)
            | Item::Details { .. }
            | Item::DetailsEnd
            | Item::Summary
            | Item::SummaryEnd
                if in_row =>
            {
                self.html_text(" ");
            }
            Item::Rule => {
                self.flush();
                self.push(MdBlock::Rule);
            }
            Item::Block | Item::Heading(_, true) => self.flush(),
            Item::Heading(level, false) => self.heading(level),
            Item::Details { open } => {
                self.flush();
                self.open.push(Open::Details { summary: None, blocks: Vec::new(), open });
            }
            Item::DetailsEnd => {
                self.flush();
                if matches!(self.open.last(), Some(Open::Summary(_))) {
                    self.close_top();
                }
                if matches!(self.open.last(), Some(Open::Details { .. })) {
                    self.close_top();
                }
            }
            // A summary is the first in its details; another is a paragraph.
            Item::Summary => {
                self.flush();
                if matches!(self.open.last(), Some(Open::Details { summary: None, .. })) {
                    self.open.push(Open::Summary(Vec::new()));
                }
            }
            Item::SummaryEnd => {
                self.flush();
                if matches!(self.open.last(), Some(Open::Summary(_))) {
                    self.close_top();
                }
            }
        }
    }

    /// HTML's text, its runs of white space one space, as a browser (and
    /// the Mac) draws it.
    fn html_text(&mut self, text: &str) {
        if self.pre > 0 {
            self.text(text, true);
            return;
        }
        let mut space = self.spans.last().is_none_or(|s| s.text.ends_with(char::is_whitespace));
        let mut collapsed = String::with_capacity(text.len());
        for c in text.chars() {
            if c.is_ascii_whitespace() {
                if !space {
                    collapsed.push(' ');
                }
                space = true;
            } else {
                collapsed.push(c);
                space = false;
            }
        }
        self.text(&collapsed, false);
    }

    /// Close the `<details>` and `<summary>` left open on top, so what
    /// opened before them (a list item, a quote) can close.
    fn close_html(&mut self) {
        while matches!(self.open.last(), Some(Open::Details { .. } | Open::Summary(_))) {
            self.flush();
            self.close_top();
        }
    }

    /// Close the [`Open::Details`] or [`Open::Summary`] on top.
    fn close_top(&mut self) {
        match self.open.pop() {
            Some(Open::Summary(blocks)) => {
                let mut spans: Vec<MdSpan> = Vec::new();
                for block in blocks {
                    if let MdBlock::Paragraph { spans: more }
                    | MdBlock::Heading { spans: more, .. } = block
                    {
                        if !spans.is_empty() {
                            spans.push(MdSpan { text: " ".into(), ..MdSpan::default() });
                        }
                        spans.extend(more);
                    }
                }
                match self.open.last_mut() {
                    Some(Open::Details { summary: summary @ None, .. }) => *summary = Some(spans),
                    _ if !spans.is_empty() => self.push(MdBlock::Paragraph { spans }),
                    _ => {}
                }
            }
            Some(Open::Details { summary, blocks, open }) => {
                self.push(MdBlock::Details { summary: summary.unwrap_or_default(), blocks, open });
            }
            Some(other) => self.open.push(other),
            None => {}
        }
    }

    /// Add a finished block to whatever is open.
    fn push(&mut self, block: MdBlock) {
        match self.open.last_mut() {
            Some(Open::Quote(blocks)) => blocks.push(block),
            Some(Open::Item(item)) => item.blocks.push(block),
            Some(Open::Details { blocks, .. } | Open::Summary(blocks)) => blocks.push(block),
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
        self.close_html();
        self.root
    }
}

/// Whether a link to `url` goes to a plugin's `link` handler: not a web
/// page, nor one of the app's own references.
fn handled_link(url: &str, web: bool) -> bool {
    let url = url.trim();
    !web && !url.is_empty() && !url.starts_with("thread:") && !url.starts_with("file:")
}

/// Whether a picture's `src` is on the web, as the Mac's markdown decides
/// it: only these are pictures, and only these the Mac fetches.
fn is_web(src: &str) -> bool {
    let lower = src.get(..8).unwrap_or(src).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Whether `spans` show nothing: white space, and no picture.
fn blank(spans: &[MdSpan]) -> bool {
    spans.iter().all(|s| s.picture.is_none() && s.text.trim().is_empty())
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

    #[test]
    fn a_long_reply_keeps_every_diff_block_whole() {
        // The fake host's reply: lists, a table, then seven diff blocks
        // (one line looks like a table row) at the end of about 15 KB.
        let text = include_str!("../fake-host/src/long_diff_reply.md");
        let blocks = parse(text);
        let diffs: Vec<&str> = blocks
            .iter()
            .filter_map(|b| match b {
                MdBlock::Code { language: Some(l), code, fence: None } if l == "diff" => {
                    Some(code.as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(diffs.len(), 7);
        assert!(diffs[0].starts_with("# Hunk 1") && diffs[0].contains("\n-| `all` |"));
        assert_eq!(diffs[6].lines().count(), 26);
        assert!(
            matches!(blocks.last(), Some(MdBlock::Code { .. })),
            "nothing after the last block"
        );
    }

    const BADGE: &str = "https://greptile-static-assets.s3.amazonaws.com/badges/p1.svg?v=7";

    fn web(text: &str) -> Vec<MdBlock> {
        parse_web(text, None, &[(BADGE.to_owned(), "w:1".to_owned())])
    }

    /// Each span's text, a picture's as `[alt]`.
    fn texts(spans: &[MdSpan]) -> String {
        spans
            .iter()
            .map(|s| match &s.picture {
                Some(_) => format!("[{}]", s.text),
                None => s.text.clone(),
            })
            .collect()
    }

    #[test]
    fn a_greptile_review_folds_and_draws_its_badges() {
        let review = format!(
            "<a href=\"#\"><img alt=\"P1\" src=\"{BADGE}\" align=\"top\"></a> **Missing null check**\n\n\
             The value can be `None` here.<br>See <a href=\"https://x.y/doc\">the docs</a>.\n\n\
             <details><summary><b>Prompt To Fix With AI</b></summary>\n\n\
             `````markdown\nThis is a comment left during a code review.\n<img src=x>\n`````\n\n\
             </details>\n\n\
             <!-- greptile_comment -->\n\n\
             <sub>Reviewed by <a href=\"https://greptile.com\">Greptile</a></sub>"
        );
        let blocks = web(&review);
        let [
            MdBlock::Paragraph { spans: title },
            MdBlock::Paragraph { spans: body },
            MdBlock::Details { summary, blocks: folded, open: false },
            MdBlock::Paragraph { spans: footer },
        ] = &blocks[..]
        else {
            panic!("{blocks:#?}")
        };
        assert_eq!(texts(title), "[P1] Missing null check");
        let badge = title[0].picture.as_ref().unwrap();
        assert_eq!(badge.image.as_deref(), Some("w:1"));
        assert_eq!((badge.width, badge.height), (None, None));
        assert_eq!(title[0].link, None, "`#` isn't a web link");
        assert!(title[2].bold);
        assert_eq!(texts(body), "The value can be None here.\nSee the docs.");
        assert!(body[1].code);
        assert_eq!(body[3].link.as_deref(), Some("https://x.y/doc"));
        assert_eq!(texts(summary), "Prompt To Fix With AI");
        assert!(summary[0].bold);
        // Code stays literal, HTML and all.
        let [MdBlock::Code { code, .. }] = &folded[..] else { panic!("{folded:?}") };
        assert!(code.contains("<img src=x>"));
        // The comment is gone; the footer is small, its link a link.
        assert_eq!(texts(footer), "Reviewed by Greptile");
        assert!(footer.iter().all(|s| s.small));
        assert_eq!(footer[1].link.as_deref(), Some("https://greptile.com"));
    }

    #[test]
    fn a_greptile_summary_keeps_its_table_in_details() {
        let summary = "<h3>Greptile Summary</h3>\n\nAdds a cache.\n\n\
            <details open><summary><h3>Important Files Changed</h3></summary>\n\n\
            | Filename | Overview |\n|---|---|\n| src/a.rs | Adds <b>X</b><br>and Y |\n\n\
            </details>\n\n<h3>Sequence</h3>";
        let blocks = web(summary);
        let [
            MdBlock::Heading { level: 3, spans: title },
            MdBlock::Paragraph { .. },
            MdBlock::Details { summary, blocks: inside, open: true },
            MdBlock::Heading { level: 3, .. },
        ] = &blocks[..]
        else {
            panic!("{blocks:#?}")
        };
        assert_eq!(texts(title), "Greptile Summary");
        assert_eq!(texts(summary), "Important Files Changed");
        let [MdBlock::Table { rows, .. }] = &inside[..] else { panic!("{inside:?}") };
        assert_eq!(texts(&rows[0].cells[1].spans), "Adds X\nand Y");
        assert!(rows[0].cells[1].spans[1].bold);
    }

    #[test]
    fn a_dependabot_body_reads_as_on_github() {
        let body = "Bumps [serde](https://github.com/serde-rs/serde) from 1.0.1 to 1.0.2.\n\
            <details>\n<summary>Release notes</summary>\n\
            <p><em>Sourced from <a href=\"https://github.com/serde-rs/serde/releases\">serde's releases</a>.</em></p>\n\
            <blockquote>\n<h2>v1.0.2</h2>\n<ul>\n<li>Fix a thing (<a href=\"https://github.com/serde-rs/serde/issues/1\">#1</a>)</li>\n</ul>\n</blockquote>\n\
            </details>\n<details>\n<summary>Commits</summary>\n<ul>\n\
            <li><a href=\"https://github.com/serde-rs/serde/commit/abc\"><code>abc</code></a> Release 1.0.2</li>\n</ul>\n</details>\n<br />\n\n\n\
            [![Dependabot compatibility score](https://dependabot-badges.githubapp.com/badges/compatibility_score?dependency-name=serde)](https://docs.github.com/x)\n\n\
            Dependabot will resolve any conflicts with this PR.";
        let blocks = web(body);
        let [
            MdBlock::Paragraph { spans: bumps },
            MdBlock::Details { summary: notes, blocks: release, open: false },
            MdBlock::Details { summary: commits, blocks: list, .. },
            MdBlock::Paragraph { spans: score },
            MdBlock::Paragraph { .. },
        ] = &blocks[..]
        else {
            panic!("{blocks:#?}")
        };
        assert_eq!(texts(bumps), "Bumps serde from 1.0.1 to 1.0.2.");
        assert_eq!(texts(notes), "Release notes");
        assert_eq!(texts(commits), "Commits");
        let shown: Vec<String> = release
            .iter()
            .map(|b| match b {
                MdBlock::Paragraph { spans } | MdBlock::Heading { spans, .. } => texts(spans),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(shown, ["Sourced from serde's releases.", "v1.0.2", "Fix a thing (#1)"]);
        let MdBlock::Paragraph { spans } = &list[0] else { panic!("{list:?}") };
        assert_eq!(texts(spans), "abc Release 1.0.2");
        assert!(spans[0].code);
        assert_eq!(spans[0].link.as_deref(), Some("https://github.com/serde-rs/serde/commit/abc"));
        // A markdown picture on the web, linked: no ref from this Mac, so
        // its alt text shows, and it still links.
        let [picture] = &score[..] else { panic!("{score:?}") };
        assert_eq!(picture.text, "Dependabot compatibility score");
        assert_eq!(picture.picture.as_ref().unwrap().image, None);
        assert_eq!(picture.link.as_deref(), Some("https://docs.github.com/x"));
    }

    #[test]
    fn pictures_keep_their_size_and_local_ones_are_alt_text() {
        let blocks = web(&format!(
            "<p align=\"center\"><img src=\"{BADGE}\" width=\"40\" alt=\"logo\"></p>\n\n<img src=\"/etc/a.png\" alt=\"local\"> and ![shot](https://x.y/a.png)"
        ));
        let [MdBlock::Paragraph { spans: centred }, MdBlock::Paragraph { spans: other }] =
            &blocks[..]
        else {
            panic!("{blocks:#?}")
        };
        assert_eq!(centred[0].picture.as_ref().unwrap().width, Some(40.));
        assert_eq!(texts(other), "local and [shot]");
    }

    #[test]
    fn plain_markdown_keeps_html_as_text() {
        let blocks = parse_for_view("Vec<String> <b>x</b>", None);
        let MdBlock::Paragraph { spans } = &blocks[0] else { panic!() };
        assert_eq!(texts(spans), "Vec<String> <b>x</b>");
    }

    #[test]
    fn unclosed_and_stray_html_stays_in_shape() {
        // A details left open in a list item closes with the item.
        let blocks = web("- <details><summary>A</summary>\n\n  inside\n- next\n\n</details> after");
        let MdBlock::ItemList { items, .. } = &blocks[0] else { panic!("{blocks:#?}") };
        assert!(matches!(&items[0].blocks[..], [MdBlock::Details { .. }]), "{items:#?}");
        assert_eq!(items.len(), 2);
        // Deep details don't nest past the limit.
        let deep = web(&"<details>".repeat(10_000));
        fn depth(blocks: &[MdBlock]) -> usize {
            blocks
                .iter()
                .map(|b| match b {
                    MdBlock::Details { blocks, .. } => 1 + depth(blocks),
                    _ => 0,
                })
                .max()
                .unwrap_or(0)
        }
        assert!(depth(&deep) <= MAX_DEPTH);
        // Summaries outside details are text.
        let blocks = web("<summary>Loose</summary> </details> </summary>");
        let MdBlock::Paragraph { spans } = &blocks[0] else { panic!("{blocks:#?}") };
        assert_eq!(texts(spans), "Loose");
    }

    #[test]
    fn linked_badges_in_a_renovate_table_are_pictures_that_link() {
        let body = "| Package | Change | Age | Confidence |\n|---|---|---|---|\n\
            | [cronstrue](https://cronstrue.netlify.app) | [`3.45.0` -> `3.46.0`](https://renovatebot.com/diffs/npm/cronstrue/3.45.0/3.46.0) | \
            [![age](https://developer.mend.io/api/mc/badges/age/npm/cronstrue/3.46.0?slim=true)](https://docs.renovatebot.com/merge-confidence/) | \
            [![confidence](https://developer.mend.io/api/mc/badges/confidence/npm/cronstrue/3.45.0/3.46.0?slim=true)](https://docs.renovatebot.com/merge-confidence/) |";
        let age = "https://developer.mend.io/api/mc/badges/age/npm/cronstrue/3.46.0?slim=true";
        let blocks = parse_web(body, None, &[(age.to_owned(), "w:age".to_owned())]);
        let [MdBlock::Table { rows, .. }] = &blocks[..] else { panic!("{blocks:#?}") };
        let cells = &rows[0].cells;
        let [badge] = &cells[2].spans[..] else { panic!("{:?}", cells[2]) };
        assert_eq!(badge.text, "age");
        assert_eq!(badge.picture.as_ref().unwrap().image.as_deref(), Some("w:age"));
        assert_eq!(badge.link.as_deref(), Some("https://docs.renovatebot.com/merge-confidence/"));
        let [other] = &cells[3].spans[..] else { panic!("{:?}", cells[3]) };
        assert_eq!(other.picture.as_ref().unwrap().image, None, "no ref sent for it");
    }

    #[test]
    fn pre_keeps_its_white_space_and_stray_link_ends_keep_links() {
        let blocks = web("<pre>\nfn main() {\n    x  y\n}\n</pre>");
        assert_eq!(
            blocks,
            [MdBlock::Code {
                language: None,
                code: "fn main() {\n    x  y\n}".into(),
                fence: None
            }]
        );
        let blocks = web("[a </a> b](https://x.y)");
        let MdBlock::Paragraph { spans } = &blocks[0] else { panic!("{blocks:?}") };
        assert!(spans.iter().all(|s| s.link.as_deref() == Some("https://x.y")), "{spans:?}");
        // A stray `</pre>` closes nothing: the text stays a paragraph.
        let blocks = web("Hello </pre> there");
        assert!(matches!(&blocks[..], [MdBlock::Paragraph { .. }]), "{blocks:?}");
    }
}
