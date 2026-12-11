//! Markdown → GPUI elements, via pulldown-cmark.
//!
//! Handles what Claude actually emits: paragraphs, headings, lists (incl.
//! task lists), block quotes, rules, tables, fenced code, and inline
//! bold/italic/code/strikethrough/links. Text is parsed once into a
//! `Document`, which is drawn on every frame; streaming text parses each new
//! version.

mod html;
mod table;

use std::{borrow::Cow, rc::Rc};

pub use table::TableSort;
use table::{Align, Table};

use gpui::{
    AnyElement, App, ClipboardItem, ElementId, Font, FontStyle, FontWeight, Hsla, InteractiveText,
    SharedString, StrikethroughStyle, StyledText, TextRun, UnderlineStyle, Window, div, font,
    prelude::*, px, relative,
};
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Tag, TagEnd};

use crate::computers::links::Origin;
use crate::ui::{
    Tooltip, fonts,
    icons::Icon,
    remote_image,
    selection::{InlineIcon, SelCtx},
    theme,
};

/// What a markdown view does with a click on a link the app doesn't open
/// itself (see `routed`): the URL, and the window the click was in.
pub type LinkHandler = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// Where an inline icon goes (`![](icon:<name>)`): a wide space that holds
/// its place in the line, which the icon is drawn over.
const ICON_SPACE: &str = "\u{2003}";

#[derive(Debug)]
enum Block {
    Html(html::Group, Vec<Block>),
    Picture {
        index: usize,
        alt: String,
        width: Option<html::Width>,
        link: Option<String>,
    },
    Paragraph(Inline),
    Heading(u8, Inline),
    /// Shared: drawn (and its copy button made) every frame.
    Code {
        lang: Option<String>,
        text: SharedString,
        /// Its closing fence has been written (an indented block counts as
        /// closed): a plugin may draw it (see `FenceHandler`).
        closed: bool,
    },
    List {
        start: Option<u64>,
        items: Vec<Vec<Block>>,
    },
    Quote(Vec<Block>),
    Rule,
    /// Shared with its copy buttons' click handlers.
    Table(Rc<Table>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Style {
    bold: bool,
    italic: bool,
    code: bool,
    strike: bool,
    link: bool,
    /// A link to something the app shows (see `app_reference`), or one a
    /// plugin handles (`routed`): drawn like a chip.
    reference: bool,
}

#[derive(Debug)]
struct Link {
    /// Position in the original Markdown, including links in other blocks.
    source_offset: usize,
    range: std::ops::Range<usize>,
    url: String,
    /// Shown when the link is hovered. Empty: nothing.
    title: String,
    /// Drawn as a chip (see `Style::reference`).
    chip: bool,
}

#[derive(Debug, PartialEq)]
struct InlinePicture {
    index: usize,
    alt: std::ops::Range<usize>,
    width: Option<html::Width>,
    /// Alt text that isn't in the line (a web picture in a heading): what
    /// shows if the picture can't.
    fallback: Option<String>,
    /// Where a click goes (`<a><img></a>`), rather than to the gallery.
    link: Option<String>,
}

#[derive(Debug, Default)]
struct Inline {
    anchor: Option<String>,
    /// Shared once built: cloned cheaply on every frame instead of keeping a
    /// second copy alongside a `String`.
    text: SharedString,
    /// Contiguous (len, style) spans covering `text`.
    spans: Vec<(usize, Style)>,
    links: Vec<Link>,
    /// Icons drawn over `ICON_SPACE`s, by the space's offset in `text`.
    icons: Vec<(usize, Icon)>,
    /// Gallery index and alt-text range for each local picture in this block.
    pictures: Vec<InlinePicture>,
    /// Pictures that start the paragraph (a review bot's badge), drawn
    /// beside its text rather than below it. Only in web markdown.
    leading: Vec<LeadingPicture>,
}

/// Accumulates inline text while parsing, then converts `text` into a single
/// [`SharedString`] on [`Self::finish`].
#[derive(Default)]
struct InlineBuilder {
    text: String,
    spans: Vec<(usize, Style)>,
    links: Vec<Link>,
    icons: Vec<(usize, Icon)>,
    pictures: Vec<InlinePicture>,
    leading: Vec<LeadingPicture>,
}

#[derive(Debug, PartialEq)]
struct LeadingPicture {
    index: usize,
    alt: String,
    link: Option<String>,
}

impl Inline {
    /// The finished text, shared: a cheap reference-counted handle clone.
    fn source(&self) -> SharedString {
        self.text.clone()
    }
}

impl InlineBuilder {
    fn push(&mut self, text: &str, style: Style) {
        if text.is_empty() {
            return;
        }
        self.text.push_str(text);
        match self.spans.last_mut() {
            Some((len, last)) if *last == style => *len += text.len(),
            _ => self.spans.push((text.len(), style)),
        }
    }

    fn is_blank(&self) -> bool {
        self.text.trim().is_empty() && self.pictures.is_empty() && self.leading.is_empty()
    }

    fn finish(mut self) -> Inline {
        self.linkify();
        Inline {
            anchor: None,
            text: self.text.into(),
            spans: self.spans,
            links: self.links,
            icons: self.icons,
            pictures: self.pictures,
            leading: self.leading,
        }
    }

    /// Turn bare web addresses in the text into links, as GitHub does.
    /// CommonMark only links `<https://…>`, but Claude writes them bare.
    /// Code and existing links are left alone. Runs once the text is
    /// complete, because the parser can split one address over several text
    /// events.
    fn linkify(&mut self) {
        // Runs of text that's neither code nor already a link.
        let mut plain: Vec<std::ops::Range<usize>> = Vec::new();
        let mut at = 0;
        for &(len, style) in &self.spans {
            if !style.code && !style.link {
                match plain.last_mut() {
                    Some(run) if run.end == at => run.end += len,
                    _ => plain.push(at..at + len),
                }
            }
            at += len;
        }
        let found: Vec<_> = plain
            .into_iter()
            .flat_map(|run| {
                bare_urls(&self.text[run.clone()])
                    .into_iter()
                    .map(move |r| run.start + r.start..run.start + r.end)
            })
            .collect();
        for range in found {
            self.mark_link(range.clone());
            let url = self.text[range.clone()].to_owned();
            self.links.push(Link {
                source_offset: 0,
                range,
                url,
                title: String::new(),
                chip: false,
            });
        }
        self.links.sort_by_key(|l| l.range.start);
    }

    /// Style `range` as a link, splitting the spans it starts or ends in.
    fn mark_link(&mut self, range: std::ops::Range<usize>) {
        let mut spans = Vec::with_capacity(self.spans.len() + 2);
        let mut at = 0;
        for &(len, style) in &self.spans {
            let (start, end) = (at, at + len);
            at = end;
            let cuts = [start, range.start.clamp(start, end), range.end.clamp(start, end), end];
            for pair in cuts.windows(2) {
                if pair[1] > pair[0] {
                    let inside = range.start <= pair[0] && pair[1] <= range.end;
                    spans.push((pair[1] - pair[0], Style { link: style.link || inside, ..style }));
                }
            }
        }
        self.spans = spans;
    }
}

/// Where bare `http://` and `https://` addresses are in `text`, following
/// GitHub's autolink rules: an address starts at a word boundary and ends at
/// whitespace or `<`, without the punctuation that ends a sentence after it
/// or a `)` it didn't open.
fn bare_urls(text: &str) -> Vec<std::ops::Range<usize>> {
    // Same byte offsets as `text`. Every index below comes from `find`,
    // `char_indices` or stepping over ASCII, so slices fall on characters.
    let lower = text.to_ascii_lowercase();
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(offset) = lower[from..].find("http") {
        let start = from + offset;
        from = start + 4;
        let after_word =
            text[..start].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '/');
        let scheme = ["https://", "http://"].into_iter().find(|s| lower[start..].starts_with(s));
        let (Some(scheme), false) = (scheme, after_word) else {
            continue;
        };
        let mut end = text[start..]
            .char_indices()
            .find(|&(_, c)| {
                c.is_whitespace()
                    || matches!(c, '<' | '>' | '"' | '`')
                    || (!c.is_ascii() && !c.is_alphanumeric())
            })
            .map_or(text.len(), |(i, _)| start + i);
        loop {
            let url = &text[start..end];
            let trailing = match url.chars().next_back() {
                Some('?' | '!' | '.' | ',' | ':' | ';' | '*' | '_' | '~' | '\'') => true,
                Some(')') => url.matches(')').count() > url.matches('(').count(),
                _ => false,
            };
            if !trailing {
                break;
            }
            end -= 1;
        }
        if text[start + scheme.len()..end].chars().any(|c| c.is_alphanumeric()) {
            found.push(start..end);
            from = end;
        }
    }
    found
}

enum Container {
    Html(html::Group, Vec<Block>),
    Root(Vec<Block>),
    Quote(Vec<Block>),
    List { start: Option<u64>, items: Vec<Vec<Block>> },
    Item(Vec<Block>),
}

impl Container {
    fn blocks(&mut self) -> &mut Vec<Block> {
        match self {
            Container::Html(_, b)
            | Container::Root(b)
            | Container::Quote(b)
            | Container::Item(b) => b,
            // Stray blocks directly in a list become their own item.
            Container::List { items, .. } => {
                let last = items.len();
                items.push(Vec::new());
                &mut items[last]
            }
        }
    }
}

struct TableState {
    header: Vec<Inline>,
    rows: Vec<Vec<Inline>>,
    in_head: bool,
    written: Vec<Option<Align>>,
    /// Each cell's markdown, header row first (see `Table::source`).
    source: Vec<Vec<String>>,
}

/// `routed_links`: a plugin handles the links the app doesn't (see `routed`).
#[cfg(test)]
fn parse(text: &str, routed_links: bool) -> Vec<Block> {
    Document::parse(text, routed_links).blocks
}

/// `web`: markdown written for the web (see `Document::for_web`).
fn parse_document(text: &str, routed_links: bool, base: Option<&url::Url>, web: bool) -> Document {
    let mut gallery = Vec::new();
    // Where a picture's `src` is: a path on disk, or (on the web) its URL.
    let resolve = |src: &str| {
        if web && is_web(src) {
            return Some(src.to_owned());
        }
        base.and_then(|base| base.join(src).ok())
            .and_then(|url| url.to_file_path().ok())
            .and_then(|p| p.into_os_string().into_string().ok())
    };
    let mut in_paragraph = false;
    let mut section_links = false;
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut stack = vec![Container::Root(Vec::new())];
    let mut inline: Option<InlineBuilder> = None;
    let mut heading: Option<u8> = None;
    let mut code: Option<(Option<String>, String, bool)> = None;
    let mut table: Option<TableState> = None;
    let mut style = Style::default();
    let mut link_stack: Vec<(usize, String, String)> = Vec::new();
    // Inside an inline icon's `![…]`: its alt text isn't drawn.
    let mut in_icon = false;
    let mut picture_alt = false;
    let chip = |url: &str| app_reference(url).is_some() || (routed_links && routed(url));

    // Add a block to the innermost open container (a new root if every
    // container was closed, which balanced events never do).
    fn push_block(stack: &mut Vec<Container>, block: Block) {
        match stack.last_mut() {
            Some(top) => top.blocks().push(block),
            None => stack.push(Container::Root(vec![block])),
        }
    }

    // Flush pending inline text as a paragraph (or heading).
    fn flush(
        stack: &mut Vec<Container>,
        inline: &mut Option<InlineBuilder>,
        heading: &mut Option<u8>,
    ) {
        if let Some(text) = inline.take()
            && !text.is_blank()
        {
            let text = text.finish();
            let block = match heading.take() {
                Some(level) => Block::Heading(level, text),
                None => Block::Paragraph(text),
            };
            push_block(stack, block);
        }
    }

    let mut excess_groups = 0usize;
    for (item, range) in html::events(text, options, base.is_some() || web) {
        let event = match item {
            html::Item::Markdown(event) => event,
            html::Item::Text(s) => {
                let inline = inline.get_or_insert_default();
                let mut normalized = String::new();
                let mut space =
                    inline.text.is_empty() || inline.text.ends_with(char::is_whitespace);
                for c in s.chars() {
                    if c.is_ascii_whitespace() {
                        if !space {
                            normalized.push(' ');
                        }
                        space = true;
                    } else {
                        normalized.push(c);
                        space = false;
                    }
                }
                inline.push(&normalized, style);
                continue;
            }
            html::Item::Open(group) => {
                flush(&mut stack, &mut inline, &mut heading);
                if stack.len() < 128 {
                    stack.push(Container::Html(group, vec![]));
                } else {
                    excess_groups += 1;
                }
                continue;
            }
            html::Item::Close(name) => {
                if excess_groups > 0 {
                    excess_groups -= 1;
                    continue;
                }
                if matches!(stack.last(), Some(Container::Html(g, _)) if g.name == name) {
                    flush(&mut stack, &mut inline, &mut heading);
                    if let Some(Container::Html(group, blocks)) = stack.pop()
                        && let Some(parent) = stack.last_mut()
                    {
                        parent.blocks().push(Block::Html(group, blocks));
                    }
                }
                continue;
            }
            html::Item::Picture { src, alt, width } => {
                if let Some(path) = resolve(&src) {
                    let leading = web
                        && in_paragraph
                        && table.is_none()
                        && heading.is_none()
                        && inline.as_ref().is_some_and(|i| i.text.trim().is_empty());
                    if leading && let Some(content) = inline.as_mut() {
                        content.leading.push(LeadingPicture {
                            index: gallery.len(),
                            alt,
                            link: link_stack
                                .last()
                                .map(|(_, link, _)| link.clone())
                                .filter(|link| !link.is_empty()),
                        });
                    } else if table.is_some() || heading.is_some() {
                        let content = inline.get_or_insert_default();
                        let at = content.text.len();
                        // A web picture shows under the line (or its alt
                        // text, if it can't be fetched): don't say it twice.
                        let separate = web && is_web(&path);
                        if !separate {
                            content.push(&alt, style);
                        }
                        content.pictures.push(InlinePicture {
                            index: gallery.len(),
                            alt: at..content.text.len(),
                            width,
                            link: link_stack
                                .last()
                                .map(|(_, link, _)| link.clone())
                                .filter(|link| separate && !link.is_empty()),
                            fallback: separate.then_some(alt),
                        });
                    } else {
                        flush(&mut stack, &mut inline, &mut heading);
                        if let Some(parent) = stack.last_mut() {
                            parent.blocks().push(Block::Picture {
                                index: gallery.len(),
                                alt,
                                width,
                                link: link_stack.last().map(|(_, link, _)| link.clone()),
                            });
                        }
                    }
                    gallery.push(path);
                } else {
                    inline.get_or_insert_default().push(&alt, style);
                }
                continue;
            }
        };
        if in_icon {
            in_icon = !matches!(event, Event::End(TagEnd::Image));
            continue;
        }
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {
                    in_paragraph = true;
                    if table.is_none() {
                        flush(&mut stack, &mut inline, &mut heading);
                        inline = Some(InlineBuilder::default());
                    }
                }
                Tag::Heading { level, .. } => {
                    flush(&mut stack, &mut inline, &mut heading);
                    heading = Some(heading_level(level));
                    inline = Some(InlineBuilder::default());
                }
                Tag::CodeBlock(kind) => {
                    flush(&mut stack, &mut inline, &mut heading);
                    let (lang, closed) = match kind {
                        CodeBlockKind::Fenced(lang) => {
                            let lang = lang.split_whitespace().next().map(str::to_owned);
                            (lang, fence_closed(text.get(range).unwrap_or_default()))
                        }
                        CodeBlockKind::Indented => (None, true),
                    };
                    code = Some((lang, String::new(), closed));
                }
                Tag::List(start) => {
                    flush(&mut stack, &mut inline, &mut heading);
                    stack.push(Container::List { start, items: Vec::new() });
                }
                Tag::Item => {
                    flush(&mut stack, &mut inline, &mut heading);
                    stack.push(Container::Item(Vec::new()));
                }
                Tag::BlockQuote(_) => {
                    flush(&mut stack, &mut inline, &mut heading);
                    stack.push(Container::Quote(Vec::new()));
                }
                Tag::Table(alignments) => {
                    flush(&mut stack, &mut inline, &mut heading);
                    table = Some(TableState {
                        header: Vec::new(),
                        rows: Vec::new(),
                        in_head: false,
                        written: alignments.iter().map(|&a| Align::written(a)).collect(),
                        source: Vec::new(),
                    });
                }
                Tag::TableHead => {
                    if let Some(t) = &mut table {
                        t.in_head = true;
                        t.source.push(Vec::new());
                    }
                }
                Tag::TableRow => {
                    if let Some(t) = &mut table {
                        t.rows.push(Vec::new());
                        t.source.push(Vec::new());
                    }
                }
                Tag::TableCell => {
                    inline = Some(InlineBuilder::default());
                    if let Some(row) = table.as_mut().and_then(|t| t.source.last_mut()) {
                        row.push(text.get(range).unwrap_or("").trim().to_owned());
                    }
                }
                Tag::Emphasis => style.italic = true,
                Tag::Strong => style.bold = true,
                Tag::Strikethrough => style.strike = true,
                Tag::Link { dest_url, title, .. } => {
                    let section = dest_url.starts_with('#')
                        && !dest_url
                            .strip_prefix("#L")
                            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
                    section_links |= section && base.is_some();
                    let dest_url = base
                        .filter(|_| !section)
                        .and_then(|base| base.join(&dest_url).ok())
                        .map_or_else(|| dest_url.into_string(), String::from);
                    let start = inline.as_ref().map_or(0, |i| i.text.len());
                    style.link = true;
                    style.reference = chip(&dest_url);
                    let title = if let Some(path) = local_file_link(&dest_url) {
                        let action = format!("Open in Hali · {path}");
                        if title.trim().is_empty() {
                            action
                        } else {
                            format!("{title} — {action}")
                        }
                    } else {
                        title.to_string()
                    };
                    link_stack.push((start, dest_url, title));
                }
                // Other pictures read as their alt text.
                Tag::Image { dest_url, .. } => {
                    if let Some(icon) = dest_url.strip_prefix("icon:").and_then(Icon::from_name) {
                        let inline = inline.get_or_insert_default();
                        inline.icons.push((inline.text.len(), icon));
                        inline.push(ICON_SPACE, style);
                        in_icon = true;
                    } else if let Some(path) = resolve(&dest_url) {
                        let inline = inline.get_or_insert_default();
                        let at = inline.text.len();
                        inline.pictures.push(InlinePicture {
                            index: gallery.len(),
                            alt: at..at,
                            width: None,
                            fallback: None,
                            link: None,
                        });
                        picture_alt = true;
                        gallery.push(path);
                    }
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph | TagEnd::Heading(_) => {
                    in_paragraph = false;
                    if table.is_none() {
                        flush(&mut stack, &mut inline, &mut heading);
                    }
                }
                TagEnd::CodeBlock => {
                    if let Some((lang, mut text, closed)) = code.take() {
                        if text.ends_with('\n') {
                            text.pop();
                        }
                        push_block(&mut stack, Block::Code { lang, text: text.into(), closed });
                    }
                }
                TagEnd::Item => {
                    flush(&mut stack, &mut inline, &mut heading);
                    if let Some(Container::Item(blocks)) = stack.pop()
                        && let Some(Container::List { items, .. }) = stack.last_mut()
                    {
                        items.push(blocks);
                    }
                }
                TagEnd::List(_) => {
                    flush(&mut stack, &mut inline, &mut heading);
                    if let Some(Container::List { start, items }) = stack.pop() {
                        push_block(&mut stack, Block::List { start, items });
                    }
                }
                TagEnd::BlockQuote(_) => {
                    flush(&mut stack, &mut inline, &mut heading);
                    if let Some(Container::Quote(blocks)) = stack.pop() {
                        push_block(&mut stack, Block::Quote(blocks));
                    }
                }
                TagEnd::TableCell => {
                    if let (Some(t), Some(cell)) = (&mut table, inline.take()) {
                        let cell = cell.finish();
                        if t.in_head {
                            t.header.push(cell);
                        } else if let Some(row) = t.rows.last_mut() {
                            row.push(cell);
                        }
                    }
                }
                TagEnd::TableHead => {
                    if let Some(t) = &mut table {
                        t.in_head = false;
                    }
                }
                TagEnd::Table => {
                    if let Some(t) = table.take() {
                        let t = Table::new(t.header, t.rows, t.written, t.source);
                        push_block(&mut stack, Block::Table(Rc::new(t)));
                    }
                }
                TagEnd::Image if std::mem::take(&mut picture_alt) => {
                    if let Some(inline) = inline.as_mut()
                        && let Some(pic) = inline.pictures.last_mut()
                    {
                        pic.alt.end = inline.text.len();
                    }
                }
                TagEnd::Emphasis => style.italic = false,
                TagEnd::Strong => style.bold = false,
                TagEnd::Strikethrough => style.strike = false,
                TagEnd::Link => {
                    if let (Some((start, url, title)), Some(inline)) =
                        (link_stack.pop(), inline.as_mut())
                    {
                        let end = inline.text.len();
                        if end > start {
                            let chip = chip(&url);
                            inline.links.push(Link {
                                source_offset: range.start,
                                range: start..end,
                                url,
                                title,
                                chip,
                            });
                        }
                    }
                    style.link = !link_stack.is_empty();
                    style.reference = link_stack.last().is_some_and(|(_, url, _)| chip(url));
                }
                _ => {}
            },
            Event::Text(text) => {
                if let Some((_, code, _)) = &mut code {
                    code.push_str(&text);
                } else {
                    inline.get_or_insert_default().push(&text, style);
                }
            }
            Event::Code(text) => {
                inline.get_or_insert_default().push(&text, Style { code: true, ..style })
            }
            Event::SoftBreak => inline.get_or_insert_default().push(" ", style),
            Event::HardBreak => inline.get_or_insert_default().push("\n", style),
            Event::Rule => {
                flush(&mut stack, &mut inline, &mut heading);
                push_block(&mut stack, Block::Rule);
            }
            Event::TaskListMarker(checked) => {
                inline.get_or_insert_default().push(if checked { "☑ " } else { "☐ " }, style)
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                inline.get_or_insert_default().push(&html, style)
            }
            _ => {}
        }
    }
    flush(&mut stack, &mut inline, &mut heading);
    // Unclosed containers (mid-stream) collapse into their parents.
    while stack.len() > 1
        && let Some(top) = stack.pop()
    {
        let block = match top {
            Container::Html(group, blocks) => Block::Html(group, blocks),
            Container::Quote(b) => Block::Quote(b),
            Container::List { start, items } => Block::List { start, items },
            Container::Item(b) => Block::List { start: None, items: vec![b] },
            Container::Root(b) => Block::Quote(b),
        };
        push_block(&mut stack, block);
    }
    if let Some((lang, text, _)) = code {
        let block = Block::Code { lang, text: text.into(), closed: false };
        push_block(&mut stack, block);
    }
    let mut blocks = match stack.pop() {
        Some(Container::Root(blocks)) => blocks,
        _ => Vec::new(),
    };
    if section_links {
        html::name_headings(&mut blocks);
    }
    Document { blocks, gallery: gallery.into(), section_links }
}

/// Whether a fenced code block's source (fences included) has its closing
/// fence: a last line of the opening fence's character, at least as many.
/// Lines in a list or a quote keep their indent and `>`s, which are skipped.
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

// ---- Rendering ----------------------------------------------------------------

/// Draws a closed fenced block in a language someone claims (`fence-info`):
/// given its language and text, the element to show in its place, or none
/// to show it as code.
pub type FenceHandler<'a> = &'a mut dyn FnMut(&str, &SharedString) -> Option<AnyElement>;

struct Ctx<'a> {
    id: SharedString,
    counter: usize,
    anchors: Option<html::Anchors>,
    sel: &'a mut SelCtx,
    gallery: Rc<[String]>,
    on_link: Option<LinkHandler>,
    image_source: Option<SharedString>,
    /// See [`Navigation::remote`].
    remote: Option<Rc<Origin>>,
    fences: Option<FenceHandler<'a>>,
    /// For measuring text (a table's columns).
    window: &'a Window,
}

impl Ctx<'_> {
    fn next_id(&mut self) -> ElementId {
        self.counter += 1;
        ElementId::NamedInteger(self.id.clone(), self.counter as u64)
    }
}

/// Markdown text, parsed: draw it with `render` as often as it's shown.
pub struct Document {
    section_links: bool,
    blocks: Vec<Block>,
    gallery: Rc<[String]>,
}

impl Document {
    /// With `routed_links`, the links the app doesn't open itself (see
    /// `routed`) are drawn as chips for an `on_link` handler: pass whether
    /// `render` will get one.
    pub fn parse(text: &str, routed_links: bool) -> Self {
        Self::for_file(text, routed_links, None)
    }

    /// Markdown in a file pane resolves local destinations from its document.
    pub fn for_file(text: &str, routed_links: bool, path: Option<&str>) -> Self {
        let base = path.and_then(|p| url::Url::from_file_path(p).ok());
        parse_document(text, routed_links, base.as_ref(), false)
    }

    /// Markdown written for the web (a GitHub comment): its HTML is drawn,
    /// and `http(s)` pictures are downloaded (see `remote_image`). Agent
    /// text isn't: there `Vec<T>` is text, not a tag.
    pub fn for_web(text: &str, routed_links: bool) -> Self {
        parse_document(text, routed_links, None, true)
    }
}

/// Destinations supplied by the containing view for interactive links.
#[derive(Default)]
pub struct Navigation {
    pub on_link: Option<LinkHandler>,
    pub image_source: Option<SharedString>,
    pub scroll: Option<gpui::ScrollHandle>,
    /// The text is from another computer (a thread there, or a panel it
    /// draws): its file links name files there and open in a pane that
    /// computer draws; of its other links only web pages and that
    /// computer's own threads (qualified) open.
    pub remote: Option<Rc<Origin>>,
}

/// Draw parsed markdown. `id` must be unique among siblings (e.g. the item
/// id); all text is made selectable through `sel`. `on_link` gets clicks on
/// the links the app doesn't open itself, which are drawn as chips when the
/// document was parsed for it; without it they open outside the app.
/// `fences` may draw closed fenced blocks its own way. `window` measures
/// text (a table's columns).
pub fn render<'a>(
    id: impl Into<SharedString>,
    doc: &Document,
    sel: &'a mut SelCtx,
    navigation: Navigation,
    fences: Option<FenceHandler<'a>>,
    window: &'a Window,
) -> AnyElement {
    let Navigation { on_link, image_source, scroll, remote } = navigation;
    let blocks = &doc.blocks;
    let mut ctx = Ctx {
        id: id.into(),
        counter: 0,
        anchors: scroll.filter(|_| doc.section_links).map(html::Anchors::new),
        sel,
        gallery: doc.gallery.clone(),
        on_link,
        image_source,
        remote,
        fences,
        window,
    };
    div()
        .flex()
        .flex_col()
        .gap_3()
        .w_full()
        .children(blocks.iter().map(|b| render_block(b, &mut ctx)))
        .into_any_element()
}

fn render_block(block: &Block, ctx: &mut Ctx<'_>) -> AnyElement {
    match block {
        Block::Html(group, blocks) => html::render(group, blocks, ctx),
        Block::Picture { index, alt, width, link } => {
            picture(*index, alt, *width, link.as_deref(), ctx)
        }
        Block::Paragraph(inline) => render_inline(inline, ctx, theme::text()).into_any_element(),
        Block::Heading(level, inline) => {
            let size = fonts::scaled(match level {
                1 => 20.,
                2 => 17.,
                3 => 15.,
                _ => 14.,
            });
            let element = div()
                .pt_1()
                .text_size(size)
                .font_weight(FontWeight::SEMIBOLD)
                .child(render_inline(inline, ctx, theme::text()));
            if let Some((anchors, key)) = ctx.anchors.as_ref().zip(inline.anchor.as_deref()) {
                let anchor = anchors.heading(key);
                element.id(ctx.next_id()).anchor_scroll(Some(anchor)).into_any_element()
            } else {
                element.into_any_element()
            }
        }
        Block::Code { lang, text, closed } => {
            let drawn = match (lang, *closed, ctx.fences.as_mut()) {
                (Some(lang), true, Some(fences)) => fences(lang, text),
                _ => None,
            };
            drawn.unwrap_or_else(|| render_code(lang.as_deref(), text, ctx))
        }
        Block::List { start, items } => div()
            .flex()
            .flex_col()
            .gap_1()
            .children(items.iter().enumerate().map(|(i, item)| {
                let marker = match start {
                    Some(n) => format!("{}.", n + i as u64),
                    None => "•".to_owned(),
                };
                div()
                    .flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_none()
                            .min_w(px(14.))
                            .text_color(theme::text_faint())
                            .child(marker),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .flex_1()
                            .min_w_0()
                            .children(item.iter().map(|b| render_block(b, ctx))),
                    )
            }))
            .into_any_element(),
        Block::Quote(blocks) => div()
            .flex()
            .flex_col()
            .gap_2()
            .pl_3()
            .border_l_2()
            .border_color(theme::border_strong())
            .text_color(theme::text_muted())
            .children(blocks.iter().map(|b| render_block(b, ctx)))
            .into_any_element(),
        Block::Rule => div().h(px(1.)).w_full().bg(theme::border()).into_any_element(),
        Block::Table(t) => table::render(t, ctx),
    }
}

/// A link to something the app shows in a pane, `thread:<id>` or
/// `file:/absolute/path`:
/// clicking it opens it in the app.
fn app_reference(url: &str) -> Option<&str> {
    let thread = url.strip_prefix("thread:").is_some_and(|id| !id.is_empty());
    let file = url.starts_with("file:/") && !url.starts_with("file://");
    (thread || file).then_some(url)
}

/// A literal absolute path or local file URL. Only URLs encode characters
/// and carry query strings and fragments separately from their paths.
fn local_file_link(url: &str) -> Option<Cow<'_, str>> {
    if url.starts_with('/') && !url.starts_with("//") {
        return Some(Cow::Borrowed(url));
    }
    if !url.get(..7)?.eq_ignore_ascii_case("file://") {
        return None;
    }
    let url = url::Url::parse(url).ok()?;
    let mut path = file_url_path(&url)?;
    // `#L<line>` opens the viewer at that line, for every file type.
    if let Some(fragment) = url.fragment()
        && let Some(line) = fragment
            .strip_prefix('L')
            .and_then(|s| s.split('-').next())
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&n| n > 0)
    {
        path.push(':');
        path.push_str(&line.to_string());
    }
    Some(Cow::Owned(path))
}

/// The path `file:` URL `url` names: as this computer reads it, or else
/// as written (`file:///srv/a.rs` on Windows, which has no drive): a path
/// another computer's text names, or one rooted on this drive, as a plain
/// `/srv/a.rs` is.
pub(crate) fn file_url_path(url: &url::Url) -> Option<String> {
    if let Ok(path) = url.to_file_path() {
        return path.into_os_string().into_string().ok();
    }
    if url.host_str().is_some_and(|h| !h.is_empty() && !h.eq_ignore_ascii_case("localhost")) {
        return None;
    }
    let path = percent_encoding::percent_decode_str(url.path()).decode_utf8().ok()?;
    path.starts_with('/').then(|| path.into_owned())
}

/// A link the app opens without help: one of its references, or a web page.
pub fn opens_itself(url: &str) -> bool {
    local_file_link(url).is_some() || app_reference(url).is_some() || is_web(url)
}

/// Open a link someone clicked: an app reference in the app, a web page in
/// the app's browser if a plugin shows them (⌘- or ⌥-click: the default
/// browser; the other way round if Settings → Browser says so, except for
/// links another plugin claims), anything else with `on_link`, or outside
/// the app without one.
pub fn follow_link(url: &str, on_link: Option<&LinkHandler>, window: &mut Window, cx: &mut App) {
    follow_link_from(url, on_link, None, None, window, cx)
}

fn follow_link_from(
    url: &str,
    on_link: Option<&LinkHandler>,
    image_source: Option<(&str, usize)>,
    remote: Option<&Origin>,
    window: &mut Window,
    cx: &mut App,
) {
    let plain = !(crate::plugins::keys::secondary(window.modifiers()) || window.modifiers().alt);
    if let Some(origin) = remote {
        // A file or app link in another computer's thread names something
        // there: never this computer's file or thread of the same name.
        if let Some(path) = remote_file_link(url) {
            let source = image_source.map(|(source, _)| source);
            crate::computers::links::open_file(origin, &path, url, source, cx);
            return;
        }
        if !remote_link_opens(url) {
            return;
        }
    }
    if let Some(path) = local_file_link(url) {
        crate::plugins::registry::open_file_link(path.into_owned(), image_source, cx);
    } else if app_reference(url).is_some() {
        crate::plugins::registry::open_link(url, cx)
    } else if routed(url) {
        match on_link {
            Some(on_link) => on_link(url, window, cx),
            None => cx.open_url(url),
        }
    } else if is_web(url) {
        let claimed = crate::plugins::registry::claimed_link(url, cx).is_some();
        let flipped = !claimed && crate::plugins::registry::web_links_external(cx);
        if plain != flipped
            && (claimed || crate::plugins::registry::resolve_reference(url, cx).is_ok())
        {
            crate::plugins::registry::open_link(url, cx)
        } else {
            cx.open_url(url)
        }
    } else {
        cx.open_url(url)
    }
}

/// The file on another computer a link in its text names: an absolute
/// path or `file:` URL, as [`local_file_link`] reads one here, or a
/// `file:/…` reference (an `@file` mention).
fn remote_file_link(url: &str) -> Option<Cow<'_, str>> {
    local_file_link(url)
        .or_else(|| app_reference(url).and_then(|r| r.strip_prefix("file:")).map(Cow::Borrowed))
}

/// What else a link in another computer's thread may open here: a web
/// page, or another of that computer's threads (qualified, `thread:remote:…`).
fn remote_link_opens(url: &str) -> bool {
    is_web(url)
        || url.strip_prefix("thread:").is_some_and(|id| crate::computers::ids::remote(id).is_some())
}

/// The most web pictures [`web_pictures`] names: a comment with more is
/// either generated or hostile, and the rest show their alt text.
const MAX_WEB_PICTURES: usize = 64;

/// The `http(s)` pictures `text`, read as [`Document::for_web`] reads it,
/// shows (`<img src>`, `![](…)`), as written, each once, in order: what a
/// phone may ask the Mac to fetch for it. Cheap when there are none.
pub fn web_pictures(text: &str) -> Vec<String> {
    let img = text.as_bytes().windows(4).any(|w| w.eq_ignore_ascii_case(b"<img"));
    if !img && !text.contains("![") {
        return Vec::new();
    }
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut urls: Vec<String> = Vec::new();
    for (item, _) in html::events(text, options, true) {
        let url = match item {
            html::Item::Picture { src, .. } => src,
            html::Item::Markdown(Event::Start(Tag::Image { dest_url, .. })) => {
                dest_url.into_string()
            }
            _ => continue,
        };
        if is_web(&url) && !urls.contains(&url) {
            urls.push(url);
            if urls.len() == MAX_WEB_PICTURES {
                break;
            }
        }
    }
    urls
}

/// Whether `url` is `http(s)`: a picture markdown for the web downloads.
pub(crate) fn is_web(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// A link the app doesn't open itself, so a markdown view's `on_link` gets
/// it: neither a web page nor one of the app's references.
fn routed(url: &str) -> bool {
    !opens_itself(url)
}

fn render_inline(inline: &Inline, ctx: &mut Ctx<'_>, color: Hsla) -> AnyElement {
    render_inline_with(inline, ctx, color, &|_| {})
}

/// `render_inline`, each run's font changed by `adjust` (a table's header
/// weight and tabular figures).
fn render_inline_with(
    inline: &Inline,
    ctx: &mut Ctx<'_>,
    color: Hsla,
    adjust: &dyn Fn(&mut Font),
) -> AnyElement {
    if !inline.leading.is_empty() {
        let pictures = inline.leading.iter().map(|pic| {
            div()
                .flex_none()
                .max_w_full()
                .child(picture(pic.index, &pic.alt, None, pic.link.as_deref(), ctx))
                .into_any_element()
        });
        let pictures: Vec<_> = pictures.collect();
        let mut row = div().flex().flex_wrap().items_start().gap_1p5().w_full().children(pictures);
        if !inline.text.trim().is_empty() {
            row = row
                .child(div().flex_1().min_w_0().child(render_pictured(inline, ctx, color, adjust)));
        }
        return row.into_any_element();
    }
    render_pictured(inline, ctx, color, adjust)
}

/// `inline`'s text, then the pictures in it.
fn render_pictured(
    inline: &Inline,
    ctx: &mut Ctx<'_>,
    color: Hsla,
    adjust: &dyn Fn(&mut Font),
) -> AnyElement {
    let runs = text_runs(inline, color, adjust);
    if inline.pictures.is_empty() {
        return render_runs(inline, ctx, color, runs);
    }
    let mut column = div().flex().flex_col().gap_2().w_full();
    let standalone =
        matches!(inline.pictures.as_slice(), [pic] if pic.alt == (0..inline.text.len()));
    if !standalone && !inline.text.trim().is_empty() {
        column = column.child(render_runs(inline, ctx, color, runs));
    }
    // A line's pictures sit side by side, as on a web page: badges share a
    // row, and a full-width picture takes one of its own.
    let mut row = div().flex().flex_wrap().items_start().gap_2().w_full();
    for pic in &inline.pictures {
        let alt = match &pic.fallback {
            Some(alt) => alt,
            None => inline.text.get(pic.alt.clone()).unwrap_or_default(),
        };
        row = row.child(picture(pic.index, alt, pic.width, pic.link.as_deref(), ctx));
    }
    column = column.child(row);
    column.into_any_element()
}

fn picture(
    index: usize,
    alt: &str,
    width: Option<html::Width>,
    link: Option<&str>,
    ctx: &mut Ctx<'_>,
) -> AnyElement {
    let gallery = ctx.gallery.clone();
    let path = &gallery[index];
    let fallback = SharedString::from(if alt.is_empty() { path.clone() } else { alt.to_owned() });
    let remote = is_web(path);
    let image =
        if remote { remote_image::image(path) } else { crate::ui::thumbnail::scoped_image(path) };
    let image =
        image.size_full().with_fallback(move || div().child(fallback.clone()).into_any_element());
    let el = match width {
        Some(w) => w.apply(div()),
        // A picture from the web is as big as it is (a badge stays small),
        // no wider than the column. Until it's here, it takes no room.
        None if remote => match remote_image::outcome(path) {
            Some(Ok(fetched)) => div().w(fetched.size.width).max_w_full(),
            _ => div(),
        },
        None => div().w_full(),
    };
    let link = link.map(str::to_owned);
    let anchors = ctx.anchors.clone();
    let remote = ctx.remote.clone();
    el.id(ctx.next_id())
        .cursor_pointer()
        .child(image)
        .on_click(move |_, window, cx| {
            if let Some(link) = &link {
                if !anchors.as_ref().is_some_and(|a| a.follow(link, window, cx)) {
                    follow_link_from(link, None, None, remote.as_deref(), window, cx);
                }
            } else if remote.is_none() {
                let (paths, index) = on_disk(&gallery, index);
                if !paths.is_empty() {
                    crate::plugins::registry::open_image_gallery(&paths, index, cx);
                }
            }
        })
        .into_any_element()
}

/// The gallery as files for the image viewer: a web picture is its
/// download, and is left out until it's here. `index` follows the one
/// clicked (the first, if it's left out).
fn on_disk(gallery: &[String], index: usize) -> (Vec<String>, usize) {
    let mut paths = Vec::with_capacity(gallery.len());
    let mut at = 0;
    for (i, path) in gallery.iter().enumerate() {
        let path = if is_web(path) {
            match remote_image::outcome(path) {
                Some(Ok(fetched)) => fetched.path.to_string_lossy().into_owned(),
                _ => continue,
            }
        } else {
            path.clone()
        };
        if i == index {
            at = paths.len();
        }
        paths.push(path);
    }
    (paths, at)
}

/// How `inline` is drawn, run by run: what drawing it lays out, and what
/// measuring it should.
#[cfg_attr(
    dylint_lib = "hal_lints",
    expect(
        dyn_fn_in_loop,
        reason = "`adjust` comes through the render functions as `dyn`; generics would copy them all"
    )
)]
fn text_runs(inline: &Inline, color: Hsla, adjust: &dyn Fn(&mut Font)) -> Vec<TextRun> {
    let mut runs = Vec::with_capacity(inline.spans.len());
    for &(len, style) in &inline.spans {
        let mut f = font(if style.code { fonts::mono() } else { fonts::ui() });
        if style.bold {
            f.weight = FontWeight::SEMIBOLD;
        }
        if style.italic {
            f.style = FontStyle::Italic;
        }
        adjust(&mut f);
        runs.push(TextRun {
            len,
            font: f,
            color: if style.reference {
                theme::accent()
            } else if style.link {
                theme::info()
            } else if style.code {
                theme::accent_hover()
            } else {
                color
            },
            // Code's box and chips' pills are painted under the selection
            // (`Selectable::with_code`, `with_chips`).
            background_color: None,
            underline: (style.link && !style.reference).then(|| UnderlineStyle {
                color: Some(theme::info().opacity(0.4)),
                thickness: px(1.),
                wavy: false,
            }),
            strikethrough: style
                .strike
                .then(|| StrikethroughStyle { thickness: px(1.), color: Some(color) }),
        });
    }
    runs
}

fn render_runs(inline: &Inline, ctx: &mut Ctx<'_>, color: Hsla, runs: Vec<TextRun>) -> AnyElement {
    // Icons take the color of the text they sit in.
    let icons: Vec<InlineIcon> = inline
        .icons
        .iter()
        .map(|&(at, icon)| {
            let mut start = 0;
            let style = inline.spans.iter().find_map(|&(len, style)| {
                start += len;
                (at < start).then_some(style)
            });
            let color = match style {
                Some(s) if s.reference => theme::accent(),
                Some(s) if s.link => theme::info(),
                _ => color,
            };
            InlineIcon { range: at..at + ICON_SPACE.len(), path: icon.path(), color }
        })
        .collect();
    let code = code_ranges(inline);
    let source = inline.source();
    let text = StyledText::new(source.clone()).with_runs(runs);
    if inline.links.is_empty() {
        return ctx.sel.styled(source, text).with_icons(icons).with_code(code).into_any_element();
    }
    let layout = text.layout().clone();
    let ranges: Vec<_> = inline.links.iter().map(|l| l.range.clone()).collect();
    let urls: Rc<Vec<_>> =
        Rc::new(inline.links.iter().map(|l| (l.url.clone(), l.source_offset)).collect());
    let titles: Vec<(std::ops::Range<usize>, SharedString)> = inline
        .links
        .iter()
        .filter(|l| !l.title.trim().is_empty())
        .map(|l| (l.range.clone(), l.title.clone().into()))
        .collect();
    let on_link = ctx.on_link.clone();
    let image_source = ctx.image_source.clone();
    let remote = ctx.remote.clone();
    let anchors = ctx.anchors.clone();
    let mut interactive =
        InteractiveText::new(ctx.next_id(), text).on_click(ranges, move |ix, window, cx| {
            if let Some((url, offset)) = urls.get(ix) {
                if anchors.as_ref().is_some_and(|a| a.follow(url, window, cx)) {
                    return;
                }
                follow_link_from(
                    url,
                    on_link.as_ref(),
                    image_source.as_deref().map(|id| (id, *offset)),
                    remote.as_deref(),
                    window,
                    cx,
                );
            }
        });
    if !titles.is_empty() {
        interactive = interactive.tooltip(move |ix, _, cx| {
            let (_, title) = titles.iter().find(|(range, _)| range.contains(&ix))?;
            let title = title.clone();
            Some(cx.new(|_| Tooltip(title)).into())
        });
    }
    let chips = inline.links.iter().filter(|l| l.chip).map(|l| l.range.clone()).collect();
    ctx.sel
        .wrap(source, layout, interactive.into_any_element())
        .with_icons(icons)
        .with_chips(chips)
        .with_code(code)
        .into_any_element()
}

/// The byte ranges of `inline`'s code spans (not chips), merged where they
/// touch.
fn code_ranges(inline: &Inline) -> Vec<std::ops::Range<usize>> {
    let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
    let mut start = 0;
    for &(len, style) in &inline.spans {
        let end = start + len;
        if style.code && !style.reference {
            match ranges.last_mut() {
                Some(last) if last.end == start => last.end = end,
                _ => ranges.push(start..end),
            }
        }
        start = end;
    }
    ranges
}

fn render_code(lang: Option<&str>, text: &SharedString, ctx: &mut Ctx<'_>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .w_full()
        .rounded_lg()
        .border_1()
        .border_color(theme::border())
        .bg(theme::code_bg())
        .overflow_hidden()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .px_3()
                .py_1()
                .border_b_1()
                .border_color(theme::border())
                .text_xs()
                .text_color(theme::text_faint())
                .child(lang.unwrap_or("text").to_owned())
                .child(copy_button(ctx.next_id(), text.clone())),
        )
        // Long lines wrap at the block's edge, so all of it shows.
        .child(
            div()
                .font_family(fonts::mono())
                .text_size(fonts::scaled_mono(12.5))
                .line_height(relative(1.5))
                .text_color(theme::text())
                .child(code_text(lang, text, ctx).padded(gpui::Edges {
                    top: gpui::rems(0.5).into(),
                    bottom: gpui::rems(0.5).into(),
                    left: gpui::rems(0.75).into(),
                    right: gpui::rems(0.75).into(),
                })),
        )
        .into_any_element()
}

/// A code block's text, coloured by its language when it has a known one
/// (`crate::highlight`), and selectable either way.
fn code_text(
    lang: Option<&str>,
    text: &SharedString,
    ctx: &mut Ctx<'_>,
) -> crate::ui::selection::Selectable {
    let source = text.clone();
    let Some(spans) = lang.and_then(|lang| crate::highlight::code(lang, text)) else {
        return ctx.sel.text(source);
    };
    let colours = spans.iter().map(|(range, kind)| {
        (range.clone(), gpui::HighlightStyle { color: Some(kind.color()), ..Default::default() })
    });
    let styled = StyledText::new(source.clone()).with_highlights(colours);
    ctx.sel.styled(source, styled)
}

pub fn copy_button(id: ElementId, text: SharedString) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_1()
        .px_1p5()
        .py_0p5()
        .rounded_sm()
        .cursor_pointer()
        .text_color(theme::text_faint())
        .hover(|s| s.bg(theme::surface_hover()).text_color(theme::text()))
        .child(Icon::Copy.svg().size_3().text_color(theme::text_faint()))
        .child("Copy")
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_plain(text: &str) -> Vec<Block> {
        parse(text, false)
    }

    /// The text of each chip in `p`, `|`-terminated.
    fn chip_text(p: &Inline) -> String {
        let mut at = 0;
        let mut out = String::new();
        for &(len, style) in &p.spans {
            if style.reference {
                out.push_str(&p.text[at..at + len]);
                out.push('|');
            }
            at += len;
        }
        out
    }

    #[test]
    fn code_spans_get_one_box_each_and_no_run_background() {
        let blocks = parse_plain("All 10 `blocking_io` sites, **`bold_code`** and `a`.");
        let Block::Paragraph(p) = &blocks[0] else { panic!() };
        let boxed: Vec<_> = code_ranges(p).into_iter().filter_map(|r| p.text.get(r)).collect();
        assert_eq!(boxed, ["blocking_io", "bold_code", "a"]);
        // A run background would paint over the selection highlight.
        let runs = text_runs(p, theme::text(), &|_| {});
        assert!(runs.iter().all(|run| run.background_color.is_none()));
    }

    #[test]
    fn absolute_file_links_open_in_tabs_and_explain_the_action() {
        for routed_links in [false, true] {
            let blocks = parse(
                r#"[Report](/tmp/report.log) [Notes](</tmp/file with spaces.md> "Build notes")"#,
                routed_links,
            );
            let Block::Paragraph(p) = &blocks[0] else { panic!() };
            assert_eq!(p.links[0].title, "Open in Hali · /tmp/report.log");
            assert_eq!(p.links[1].title, "Build notes — Open in Hali · /tmp/file with spaces.md");
            for link in &p.links {
                assert!(local_file_link(&link.url).is_some());
                assert!(opens_itself(&link.url));
                assert!(!routed(&link.url));
            }
        }
        assert!(local_file_link("//example.com/report.log").is_none());
    }

    #[test]
    #[cfg_attr(
        windows,
        ignore = "markdown resolves paths only in POSIX form on Windows yet (#529)"
    )]
    fn file_document_resolves_images_and_links_relative_to_its_folder() {
        let text = "![one][img]\n\n`![code](ignored.png)` [notes](../notes.md#L3)\n\n![](../b.png) ![remote](https://example.org/img.png)\n\n[img]: img/a%20b.png";
        let doc = Document::for_file(text, false, Some("/tmp/report/README.md"));
        assert_eq!(doc.gallery.as_ref(), ["/tmp/report/img/a b.png", "/tmp/b.png"]);
        let Block::Paragraph(first) = &doc.blocks[0] else { panic!() };
        assert_eq!(
            first.pictures,
            [InlinePicture { index: 0, alt: 0..3, width: None, fallback: None, link: None }]
        );
        let Block::Paragraph(links) = &doc.blocks[1] else { panic!() };
        assert_eq!(links.links[0].url, "file:///tmp/notes.md#L3");
        let Block::Paragraph(last) = &doc.blocks[2] else { panic!() };
        assert_eq!(
            last.pictures,
            [InlinePicture { index: 1, alt: 0..0, width: None, fallback: None, link: None }]
        );
        assert!(Document::parse(text, false).gallery.is_empty());
    }

    #[test]
    fn web_pictures_are_the_web_gallery() {
        let text = "<p><img src=\"https://x.y/a.svg?v=1&amp;w=2\"></p>\n\n![shot](https://x.y/b.png) ![again](https://x.y/b.png) ![local](/tmp/c.png)\n\n`<img src=https://x.y/code.png>`";
        assert_eq!(web_pictures(text), ["https://x.y/a.svg?v=1&w=2", "https://x.y/b.png"]);
        let many: Vec<String> = (0..100).map(|n| format!("![](https://x.y/{n}.png)")).collect();
        let many = many.join(" ");
        assert_eq!(web_pictures(&many).len(), MAX_WEB_PICTURES);
        assert!(web_pictures("no pictures").is_empty());
        // Renovate's linked badges in a table cell.
        let renovate = "| Age | Confidence |\n|---|---|\n| [![age](https://developer.mend.io/api/mc/badges/age/npm/cronstrue/3.46.0?slim=true)](https://docs.renovatebot.com/merge-confidence/) | [![confidence](https://developer.mend.io/api/mc/badges/confidence/npm/cronstrue/3.45.0/3.46.0?slim=true)](https://docs.renovatebot.com/merge-confidence/) |";
        assert_eq!(
            web_pictures(renovate),
            [
                "https://developer.mend.io/api/mc/badges/age/npm/cronstrue/3.46.0?slim=true",
                "https://developer.mend.io/api/mc/badges/confidence/npm/cronstrue/3.45.0/3.46.0?slim=true"
            ]
        );
    }

    #[test]
    #[cfg_attr(
        windows,
        ignore = "markdown resolves paths only in POSIX form on Windows yet (#529)"
    )]
    fn local_file_urls_resolve_before_routing() {
        for (url, path) in [
            ("file:///tmp/compare-dark.png", "/tmp/compare-dark.png"),
            ("file:///tmp/my%20notes.md#L42-L48", "/tmp/my notes.md:42"),
            ("file://localhost/tmp/a%20b%23c.rs#L143-L185", "/tmp/a b#c.rs:143"),
            ("file:///tmp/notes.txt#heading", "/tmp/notes.txt"),
            ("/tmp/a%20b#c.rs", "/tmp/a%20b#c.rs"),
        ] {
            assert_eq!(local_file_link(url).as_deref(), Some(path));
            assert!(!routed(url));
        }
        assert!(routed("file://server/share/a.rs"));
    }

    #[test]
    fn routed_links_are_chips_with_titles_and_icons() {
        let text = "Do [![](icon:check) T-1 Fix](<mention:task:T-1> \"Fix · Done\"), [mail](mailto:a@b.c) and [web](https://x.y)";
        let blocks = parse(text, true);
        let Block::Paragraph(p) = &blocks[0] else { panic!() };
        assert_eq!(p.text, format!("Do {ICON_SPACE} T-1 Fix, mail and web"));
        assert_eq!(p.links[0].url, "mention:task:T-1");
        assert_eq!(p.links[0].title, "Fix · Done");
        assert_eq!(p.icons, [(3, Icon::Check)]);
        assert_eq!(chip_text(p), format!("{ICON_SPACE} T-1 Fix|mail|"));
        // Without a handler they're plain links, the icon still drawn.
        let blocks = parse(text, false);
        let Block::Paragraph(p) = &blocks[0] else { panic!() };
        assert_eq!(chip_text(p), "");
        assert_eq!(p.icons.len(), 1);
    }

    #[test]
    fn unknown_icons_and_pictures_read_as_alt_text() {
        let blocks = parse_plain("a ![nope](icon:no-such) ![pic](x.png) b");
        let Block::Paragraph(p) = &blocks[0] else { panic!() };
        assert_eq!(p.text, "a nope pic b");
        assert!(p.icons.is_empty());
    }

    #[test]
    fn parses_mixed_blocks() {
        let blocks = parse_plain(
            "# Title\n\nSome **bold** and `code`.\n\n- a\n- b\n\n```rust\nfn x() {}\n```\n",
        );
        assert!(matches!(blocks[0], Block::Heading(1, _)));
        let Block::Paragraph(p) = &blocks[1] else { panic!() };
        assert_eq!(p.text, "Some bold and code.");
        assert!(p.spans.iter().any(|(_, s)| s.bold));
        assert!(matches!(&blocks[2], Block::List { items, .. } if items.len() == 2));
        assert!(
            matches!(&blocks[3], Block::Code { lang: Some(l), text, closed: true } if l == "rust" && text == "fn x() {}")
        );
    }

    #[test]
    fn handles_unterminated_code_fence_while_streaming() {
        let blocks = parse_plain("Here:\n\n```py\nprint(1)\n");
        assert!(matches!(&blocks[1], Block::Code { text, .. } if text.contains("print(1)")));
    }

    #[test]
    fn records_links() {
        let blocks = parse_plain("See [docs](https://example.com) now");
        let Block::Paragraph(p) = &blocks[0] else { panic!() };
        assert_eq!(p.links.len(), 1);
        assert_eq!(&p.text[p.links[0].range.clone()], "docs");
    }

    /// Each link's text and URL in `p`, and whether its text is styled as one.
    fn links(p: &Inline) -> Vec<(&str, &str, bool)> {
        p.links
            .iter()
            .map(|l| {
                let mut at = 0;
                let styled = p.spans.iter().all(|&(len, style)| {
                    let inside = l.range.start <= at && at + len <= l.range.end;
                    let overlaps = at < l.range.end && l.range.start < at + len;
                    at += len;
                    !overlaps || (inside && style.link)
                });
                (&p.text[l.range.clone()], l.url.as_str(), styled)
            })
            .collect()
    }

    #[test]
    fn bare_urls_are_links() {
        let blocks = parse_plain(
            "It's at http://web.x.localhost:1355 and its API is at **HTTPS://api.x/a_b?c=1**.\n\n\
             See [docs](https://d.e) (or https://w.org/A_(b)), `https://code.x`, nothttps://no, https:// and https://x.y/end",
        );
        let Block::Paragraph(p) = &blocks[0] else { panic!() };
        assert_eq!(
            links(p),
            [
                ("http://web.x.localhost:1355", "http://web.x.localhost:1355", true),
                ("HTTPS://api.x/a_b?c=1", "HTTPS://api.x/a_b?c=1", true),
            ]
        );
        assert!(p.spans.iter().any(|&(_, s)| s.link && s.bold));
        let Block::Paragraph(p) = &blocks[1] else { panic!() };
        assert_eq!(
            links(p),
            [
                ("docs", "https://d.e", true),
                ("https://w.org/A_(b)", "https://w.org/A_(b)", true),
                ("https://x.y/end", "https://x.y/end", true),
            ]
        );
        let text = "見て🙂https://a.b/é。次 https://c.d—e";
        let urls: Vec<&str> = bare_urls(text).into_iter().map(|r| &text[r]).collect();
        assert_eq!(urls, ["https://a.b/é", "https://c.d"]);
    }

    #[test]
    fn bare_urls_in_lists_and_tables_are_links() {
        let blocks = parse_plain("- at https://a.b.\n\n| u |\n|---|\n| https://c.d |\n");
        let Block::List { items, .. } = &blocks[0] else { panic!() };
        let Block::Paragraph(p) = &items[0][0] else { panic!() };
        assert_eq!(links(p), [("https://a.b", "https://a.b", true)]);
        let Block::Table(table) = &blocks[1] else { panic!() };
        assert_eq!(links(&table.rows[0][0]), [("https://c.d", "https://c.d", true)]);
    }

    #[test]
    fn reference_links_are_drawn_as_chips() {
        let blocks =
            parse_plain("Read [@a b.rs](<file:/p/a b.rs>), [@t](thread:42) and [web](https://x.y)");
        let Block::Paragraph(p) = &blocks[0] else { panic!() };
        let urls: Vec<&str> = p.links.iter().map(|l| l.url.as_str()).collect();
        assert_eq!(urls, ["file:/p/a b.rs", "thread:42", "https://x.y"]);
        assert_eq!(chip_text(p), "@a b.rs|@t|");
        assert!(app_reference("file:///etc/hosts").is_none());
        assert!(app_reference("thread:").is_none());
    }

    #[test]
    fn links_in_another_computers_thread_never_open_local_files() {
        for url in ["/Users/me/a.png", "file:///etc/hosts", "thread:5d2c-uuid", "file:/tmp/x"] {
            assert!(!remote_link_opens(url), "{url}");
        }
        assert!(remote_link_opens("https://example.com"));
        assert!(remote_link_opens("thread:remote:0123456789abcdef:t2"));
    }

    #[test]
    fn file_links_in_another_computers_text_name_its_files() {
        let file = |url| remote_file_link(url).map(Cow::into_owned);
        assert_eq!(file("/srv/app/a.rs:12").as_deref(), Some("/srv/app/a.rs:12"));
        assert_eq!(file("file:///srv/app/b%20c.rs").as_deref(), Some("/srv/app/b c.rs"));
        assert_eq!(file("file:///srv/app/notes.md#L4").as_deref(), Some("/srv/app/notes.md:4"));
        assert_eq!(file("file:///srv/app/main.rs#L7").as_deref(), Some("/srv/app/main.rs:7"));
        // An `@file` mention's reference.
        assert_eq!(file("file:/srv/app/a.rs").as_deref(), Some("/srv/app/a.rs"));
        // Another computer's file names on any desktop, Windows too, where
        // it has no drive.
        let parse = |url| url::Url::parse(url).unwrap();
        assert_eq!(file_url_path(&parse("file:///srv/b%20c.rs")).as_deref(), Some("/srv/b c.rs"));
        for other in
            ["https://example.com/a.rs", "thread:t1", "src/a.rs", "//host/a", "mailto:a@b.c"]
        {
            assert_eq!(file(other), None, "{other}");
        }
    }

    #[test]
    fn parses_tables() {
        let blocks = parse_plain("| a | b |\n|---|---|\n| 1 | 2 |\n");
        assert!(matches!(&blocks[0], Block::Table(t) if t.header.len() == 2 && t.rows.len() == 1));
    }

    /// Every code block's language and whether it's closed, nested ones too.
    fn closed(text: &str) -> Vec<(Option<String>, bool)> {
        fn walk(blocks: &[Block], out: &mut Vec<(Option<String>, bool)>) {
            for block in blocks {
                match block {
                    Block::Code { lang, closed, .. } => out.push((lang.clone(), *closed)),
                    Block::Quote(inner) => walk(inner, out),
                    Block::List { items, .. } => items.iter().for_each(|item| walk(item, out)),
                    _ => {}
                }
            }
        }
        let mut out = Vec::new();
        walk(&parse_plain(text), &mut out);
        out
    }

    #[test]
    fn a_fence_is_closed_once_its_closing_fence_is_written() {
        let m = || Some("mermaid".to_owned());
        assert_eq!(closed("```mermaid\ngraph TD\nA-->B\n```\n"), vec![(m(), true)]);
        // Still streaming: no closing fence yet, or only part of one.
        assert_eq!(closed("```mermaid\ngraph TD\nA-->B"), vec![(m(), false)]);
        assert_eq!(closed("```mermaid\ngraph TD\n``"), vec![(m(), false)]);
        assert_eq!(closed("```mermaid"), vec![(m(), false)]);
        // A longer opening fence needs one as long to close.
        assert_eq!(closed("````mermaid\nA\n```\nB\n````"), vec![(m(), true)]);
        assert_eq!(closed("~~~mermaid\nA\n~~~"), vec![(m(), true)]);
        // In a list and in a quote.
        assert_eq!(closed("- x\n\n  ```mermaid\n  A\n  ```\n"), vec![(m(), true)]);
        assert_eq!(closed("> ```mermaid\n> A\n> ```\n"), vec![(m(), true)]);
        // Indented code has no fence to wait for.
        assert_eq!(closed("para\n\n    code\n"), vec![(None, true)]);
    }

    #[test]
    #[cfg_attr(
        windows,
        ignore = "markdown resolves paths only in POSIX form on Windows yet (#529)"
    )]
    fn opens_itself_knows_references_and_web_pages() {
        assert!(opens_itself("thread:abc"));
        assert!(opens_itself("file:/etc/hosts"));
        assert!(opens_itself("https://example.com"));
        assert!(!opens_itself("node:A"));
        assert!(opens_itself("file:///etc/hosts"));
    }

    #[test]
    fn inline_source_shares_single_allocation_without_duplication() {
        let payload = "a".repeat(1024 * 1024);
        let blocks = parse_plain(&payload);
        let Block::Paragraph(p) = &blocks[0] else { panic!() };
        let shared = p.source();
        assert_eq!(p.text.len(), payload.len());
        assert_eq!(shared.len(), payload.len());
        // `source()` must clone the `SharedString` handle, not allocate a second copy.
        assert!(std::ptr::eq(p.text.as_ptr(), shared.as_ptr()));
    }
}
