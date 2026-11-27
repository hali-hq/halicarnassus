//! Translate the HTML elements used in Markdown files to native document
//! events. Pulldown decides what is HTML (so code remains literal). html5ever
//! handles tag boundaries, quoted attributes, and character references.
use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::Rc,
};

use gpui::{AnyElement, ScrollAnchor, ScrollHandle, div, prelude::*, px, relative};
use html5ever::tokenizer::{BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer};
use pulldown_cmark::{Event, HeadingLevel, LinkType, Options, Parser, Tag, TagEnd};

use super::{Block, Ctx, render_block};

pub(super) enum Item<'a> {
    Markdown(Event<'a>),
    Open(Group),
    Close(String),
    Text(String),
    Picture { src: String, alt: String, width: Option<Width> },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Width {
    Pixels(f32),
    Fraction(f32),
}

impl Width {
    fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        let n: f32 = value.trim_end_matches('%').parse().ok()?;
        if !n.is_finite() || n <= 0. {
            return None;
        }
        Some(if value.ends_with('%') {
            Self::Fraction(n.min(100.) / 100.)
        } else {
            Self::Pixels(n.min(8192.))
        })
    }

    pub(super) fn apply(self, el: gpui::Div) -> gpui::Div {
        match self {
            Self::Pixels(w) => el.w(px(w)),
            Self::Fraction(w) => el.w(relative(w)),
        }
        .max_w_full()
    }
}

#[derive(Debug)]
pub(super) struct Group {
    pub name: String,
    align: String,
    width: Option<Width>,
    expanded: Option<Rc<Cell<bool>>>,
}

#[derive(Default)]
struct Sink {
    items: RefCell<Vec<Item<'static>>>,
    hidden: RefCell<Option<html5ever::LocalName>>,
}

impl TokenSink for Sink {
    type Handle = ();
    fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
        let mut items = self.items.borrow_mut();
        match token {
            // `rp` is ruby's fallback text: browsers that draw ruby hide it,
            // and review bots put text in it for that reason.
            Token::TagToken(tag) if matches!(tag.name.as_ref(), "script" | "style" | "rp") => {
                let mut hidden = self.hidden.borrow_mut();
                if tag.kind == TagKind::StartTag && hidden.is_none() {
                    *hidden = Some(tag.name);
                } else if tag.kind == TagKind::EndTag && hidden.as_ref() == Some(&tag.name) {
                    *hidden = None;
                }
            }
            _ if self.hidden.borrow().is_some() => {}
            Token::CharacterTokens(s) => items.push(Item::Text(s.to_string())),
            Token::TagToken(tag) => translate_tag(&tag, &mut items),
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

pub(super) fn events(
    text: &str,
    options: Options,
    file: bool,
) -> impl Iterator<Item = (Item<'_>, Range<usize>)> {
    let mut parser = Parser::new_ext(text, options).into_offset_iter();
    let mut pending = Vec::new().into_iter();
    let mut source = 0..0;
    std::iter::from_fn(move || {
        loop {
            if let Some(item) = pending.next() {
                return Some((item, source.clone()));
            }
            let (event, range) = parser.next()?;
            let raw = match event {
                Event::Start(Tag::HtmlBlock) if file => {
                    let mut raw = String::new();
                    for (part, _) in parser.by_ref() {
                        match part {
                            Event::End(TagEnd::HtmlBlock) => break,
                            Event::Html(s) => raw.push_str(&s),
                            _ => {}
                        }
                    }
                    raw
                }
                Event::InlineHtml(s) if file => s.into_string(),
                other => return Some((Item::Markdown(other), range)),
            };
            source = range;
            pending = translate(&raw).into_iter();
        }
    })
}

fn translate(raw: &str) -> Vec<Item<'static>> {
    let input = BufferQueue::default();
    input.push_back(raw.into());
    let tok = Tokenizer::new(Sink::default(), Default::default());
    // This sink always continues, so there is no script callback to resume.
    let result = tok.feed(&input);
    debug_assert!(matches!(result, html5ever::TokenizerResult::Done));
    tok.end();
    tok.sink.items.into_inner()
}

fn translate_tag(tag: &html5ever::tokenizer::Tag, items: &mut Vec<Item<'static>>) {
    let attr = |name: &str| {
        tag.attrs.iter().find(|a| a.name.local.as_ref() == name).map(|a| a.value.as_ref())
    };
    let name = tag.name.as_ref();
    let open = tag.kind == TagKind::StartTag;
    let width = attr("width").and_then(Width::parse);
    let group = || Group {
        name: name.to_owned(),
        align: attr("align").unwrap_or("").to_ascii_lowercase(),
        width,
        expanded: (name == "details").then(|| Rc::new(Cell::new(attr("open").is_some()))),
    };
    let heading = match name {
        "h1" => Some(HeadingLevel::H1),
        "h2" => Some(HeadingLevel::H2),
        "h3" => Some(HeadingLevel::H3),
        "h4" => Some(HeadingLevel::H4),
        "h5" => Some(HeadingLevel::H5),
        "h6" => Some(HeadingLevel::H6),
        _ => None,
    };
    if let Some(level) = heading {
        if open {
            items.push(Item::Open(group()));
            items.push(Item::Markdown(Event::Start(Tag::Heading {
                level,
                id: None,
                classes: vec![],
                attrs: vec![],
            })));
        } else {
            items.push(Item::Markdown(Event::End(TagEnd::Heading(level))));
            items.push(Item::Close(name.into()));
        }
        return;
    }
    let md = match name {
        "p" | "div" | "table" | "tr" | "td" | "th" | "details" | "summary" | "sub" => {
            items.push(if open { Item::Open(group()) } else { Item::Close(name.into()) });
            return;
        }
        "img" if open => {
            if let Some(src) = attr("src") {
                items.push(Item::Picture {
                    src: src.to_owned(),
                    alt: attr("alt").unwrap_or("").to_owned(),
                    width,
                });
            }
            return;
        }
        "br" if open => Event::HardBreak,
        "hr" if open => Event::Rule,
        "strong" | "b" => {
            if open {
                Event::Start(Tag::Strong)
            } else {
                Event::End(TagEnd::Strong)
            }
        }
        "em" | "i" => {
            if open {
                Event::Start(Tag::Emphasis)
            } else {
                Event::End(TagEnd::Emphasis)
            }
        }
        "a" => {
            if open {
                Event::Start(Tag::Link {
                    link_type: LinkType::Inline,
                    dest_url: attr("href").unwrap_or("").to_owned().into(),
                    title: attr("title").unwrap_or("").to_owned().into(),
                    id: "".into(),
                })
            } else {
                Event::End(TagEnd::Link)
            }
        }
        _ => return,
    };
    items.push(Item::Markdown(md));
}

pub(super) fn render(group: &Group, blocks: &[Block], ctx: &mut Ctx<'_>) -> AnyElement {
    let row = group.name == "tr";
    let cell = matches!(group.name.as_str(), "td" | "th");
    let mut el = div().flex().min_w_0().gap_2();
    el = if row { el.flex_row() } else { el.flex_col() };
    el = if let Some(width) = group.width {
        width.apply(el)
    } else if cell {
        el.flex_1()
    } else {
        el.w_full()
    };
    el = match group.align.as_str() {
        "center" => el.items_center().text_center(),
        "right" => el.items_end().text_right(),
        _ => el,
    };
    if group.name == "sub" {
        el = el.text_xs();
    }
    if group.name == "th" {
        el = el.font_weight(gpui::FontWeight::BOLD);
    }
    if let Some(expanded) = &group.expanded {
        let open = expanded.get();
        let expanded = expanded.clone();
        let owner = ctx.sel.state.borrow().owner;
        let summary =
            blocks.iter().position(|b| matches!(b, Block::Html(g, _) if g.name == "summary"));
        let mut button = div()
            .id(ctx.next_id())
            .flex()
            .items_center()
            .gap_2()
            .cursor_pointer()
            .child(if expanded.get() { "▾" } else { "▸" });
        button = match summary {
            Some(i) => button.child(render_block(&blocks[i], ctx)),
            None => button.child("Details"),
        };
        el = el.child(button.on_click(move |_, window, cx| {
            expanded.set(!expanded.get());
            if let Some(owner) = owner {
                cx.notify(owner);
            } else {
                window.refresh();
            }
        }));
        if open {
            el = el.children(
                blocks
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| Some(*i) != summary)
                    .map(|(_, b)| render_block(b, ctx)),
            );
        }
    } else {
        el = el.children(blocks.iter().map(|b| render_block(b, ctx)));
    }
    el.into_any_element()
}

pub(super) fn name_headings(blocks: &mut [Block]) {
    fn visit(blocks: &mut [Block], counts: &mut std::collections::HashMap<String, usize>) {
        for block in blocks {
            match block {
                Block::Heading(_, inline) => {
                    let slug: String = inline
                        .text
                        .to_lowercase()
                        .chars()
                        .filter_map(|c| match c {
                            ' ' => Some('-'),
                            '-' | '_' => Some(c),
                            c if c.is_alphanumeric() => Some(c),
                            _ => None,
                        })
                        .collect();
                    let mut key = slug.clone();
                    while counts.contains_key(&key) {
                        let n = counts.entry(slug.clone()).or_default();
                        *n += 1;
                        key = format!("{slug}-{n}");
                    }
                    counts.insert(key.clone(), 0);
                    inline.anchor = Some(key);
                }
                Block::Quote(children) | Block::Html(_, children) => visit(children, counts),
                Block::List { items, .. } => {
                    for item in items {
                        visit(item, counts);
                    }
                }
                _ => {}
            }
        }
    }
    visit(blocks, &mut Default::default());
}

#[derive(Clone)]
pub(super) struct Anchors {
    scroll: ScrollHandle,
    targets: Rc<RefCell<std::collections::HashMap<String, ScrollAnchor>>>,
}
impl Anchors {
    pub fn new(scroll: ScrollHandle) -> Self {
        Self { scroll, targets: Default::default() }
    }
    pub fn heading(&self, key: &str) -> ScrollAnchor {
        let anchor = ScrollAnchor::for_handle(self.scroll.clone());
        self.targets.borrow_mut().insert(key.to_owned(), anchor.clone());
        anchor
    }
    pub fn follow(&self, url: &str, window: &mut gpui::Window, cx: &mut gpui::App) -> bool {
        let Some(target) = url.strip_prefix('#') else { return false };
        if let Some(anchor) = self.targets.borrow().get(target) {
            anchor.scroll_to(window, cx);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::markdown::Document;

    fn file(source: &str) -> Document {
        Document::for_file(source, false, Some("/project/docs/README.md"))
    }

    const BADGE: &str = "https://greptile-static-assets.s3.amazonaws.com/badges/p1.svg?v=9";

    #[test]
    fn web_markdown_draws_a_leading_badge_beside_its_text() {
        let source = format!(
            "<a href=\"\"><img alt=\"P1\" src=\"{BADGE}\" align=\"top\"></a> **QA delays tasks**\n\nNext"
        );
        let doc = Document::for_web(&source, false);
        assert_eq!(doc.gallery.as_ref(), [BADGE]);
        let [Block::Paragraph(first), Block::Paragraph(next)] = &doc.blocks[..] else {
            panic!("expected two paragraphs")
        };
        assert_eq!(first.text.trim(), "QA delays tasks");
        assert_eq!(
            first.leading,
            [super::super::LeadingPicture { index: 0, alt: "P1".into(), link: None }]
        );
        assert_eq!(next.text, "Next");
        assert!(next.leading.is_empty());
    }

    #[test]
    fn web_markdown_fetches_linked_and_markdown_pictures() {
        let source = format!(
            "<p align=center><a href=\"https://x.y\"><img src=\"{BADGE}\" width=40></a></p>\n\n![shot](https://x.y/a.png) <b>bold</b>"
        );
        let doc = Document::for_web(&source, false);
        assert_eq!(doc.gallery.as_ref(), [BADGE, "https://x.y/a.png"]);
        let [Block::Html(_, centered), Block::Paragraph(p)] = &doc.blocks[..] else {
            panic!("expected a group and a paragraph")
        };
        let [Block::Picture { link, .. }] = &centered[..] else { panic!("expected a picture") };
        assert_eq!(link.as_deref(), Some("https://x.y"));
        assert_eq!(p.text, "shot bold");
        assert_eq!(p.pictures.len(), 1);
    }

    #[test]
    fn web_pictures_in_headings_leave_the_line_and_rp_is_hidden() {
        let source = format!(
            "<h2><ruby><rp>Hidden</rp></ruby><a href=\"https://x.y\"><img alt=\"Retrigger\" src=\"{BADGE}\"></a>Score</h2>"
        );
        let doc = Document::for_web(&source, false);
        let [Block::Html(_, inside)] = &doc.blocks[..] else { panic!("expected a group") };
        let [Block::Paragraph(line) | Block::Heading(_, line)] = &inside[..] else {
            panic!("expected one line: {inside:?}")
        };
        assert_eq!(line.text, "Score");
        let [pic] = &line.pictures[..] else { panic!("expected a picture") };
        assert_eq!(pic.fallback.as_deref(), Some("Retrigger"));
        assert_eq!(pic.link.as_deref(), Some("https://x.y"));
    }

    #[test]
    fn a_plugin_asks_for_web_markdown_with_its_first_line() {
        let web = Document::for_plugin("<!-- hal:web -->\n<b>bold</b>", false, None);
        let [Block::Paragraph(p)] = &web.blocks[..] else { panic!("expected a paragraph") };
        assert_eq!(p.text, "bold");
        let plain = Document::for_plugin("<b>bold</b>", false, None);
        let [Block::Paragraph(p)] = &plain.blocks[..] else { panic!("expected a paragraph") };
        assert_eq!(p.text, "<b>bold</b>");
        assert_eq!(super::super::web_source("<!-- hal:web -->\r\nx"), Some("x"));
        assert_eq!(super::super::web_source("x <!-- hal:web -->"), None);
    }

    #[test]
    fn plain_markdown_keeps_tags_and_web_pictures_as_text() {
        let source = format!("Vec<String> <img alt=P1 src=\"{BADGE}\"> ![shot](https://x.y/a.png)");
        let doc = Document::parse(&source, false);
        assert!(doc.gallery.is_empty());
        let [Block::Paragraph(p)] = &doc.blocks[..] else { panic!("expected a paragraph") };
        assert!(p.text.starts_with("Vec<String> <img"), "{}", p.text);
        assert!(p.text.ends_with("shot"), "{}", p.text);
        // In a file, a web picture is still its alt text.
        assert!(file("![shot](https://x.y/a.png)").gallery.is_empty());
    }

    #[test]
    fn image_table_preserves_cells_captions_and_gallery_order() {
        let doc = file(
            r#"<TABLE><tr><td width='50%' align=center><img
src="../a%20b.png" width=128 alt="a > b"><br><sub><strong>One &amp; two</strong></sub></td><td><img src=other.png></td></tr></TABLE>"#,
        );
        assert_eq!(doc.gallery.as_ref(), ["/project/a b.png", "/project/docs/other.png"]);
        let [Block::Html(table, rows)] = &doc.blocks[..] else { panic!("expected table") };
        assert_eq!(table.name, "table");
        let [Block::Html(row, cells)] = &rows[..] else { panic!("expected row") };
        assert_eq!(row.name, "tr");
        assert_eq!(cells.len(), 2);
        let Block::Html(cell, contents) = &cells[0] else { panic!("expected cell") };
        assert_eq!(cell.align, "center");
        assert!(matches!(cell.width, Some(Width::Fraction(0.5))));
        let [Block::Picture { width, alt, .. }, Block::Html(_, caption)] = &contents[..] else {
            panic!("{contents:?}")
        };
        assert!(matches!(width, Some(Width::Pixels(128.))));
        assert_eq!(alt, "a > b");
        let [Block::Paragraph(text)] = &caption[..] else { panic!("expected caption") };
        assert_eq!(text.text, "One & two");
        assert!(text.spans.iter().all(|(_, style)| style.bold));
    }

    #[test]
    fn disclosure_wraps_markdown_and_leaves_code_examples_literal() {
        let doc = file(
            "<details open>\n<summary>Build</summary>\n\n```html\n<img src=example.png>\n```\n\n[guide](../guide.md)\n\n</details>\n\nOutside",
        );
        let [Block::Html(group, body), Block::Paragraph(outside)] = &doc.blocks[..] else {
            panic!("{:?}", doc.blocks)
        };
        assert!(group.expanded.as_ref().unwrap().get());
        assert_eq!(outside.text, "Outside");
        let [Block::Html(summary, _), Block::Code { text, .. }, Block::Paragraph(link)] = &body[..]
        else {
            panic!("{body:?}")
        };
        assert_eq!(summary.name, "summary");
        assert!(text.contains("<img src=example.png>"));
        assert!(doc.gallery.is_empty());
        assert_eq!(link.links[0].url, "file:///project/guide.md");
    }

    #[test]
    fn html_and_markdown_share_section_names_and_relative_links() {
        let doc = file(
            "<p align=center><a href='#install-1'>Next</a> · <a href='a.md'>Page</a></p>\n\n<h1>Install</h1>\n\n## Install",
        );
        let [Block::Html(group, nav), Block::Html(_, title), Block::Heading(_, second)] =
            &doc.blocks[..]
        else {
            panic!("{:?}", doc.blocks)
        };
        let [Block::Paragraph(nav)] = &nav[..] else { panic!("expected nav") };
        assert_eq!(group.align, "center");
        assert_eq!(nav.links[0].url, "#install-1");
        assert_eq!(nav.links[1].url, "file:///project/docs/a.md");
        let [Block::Heading(_, first)] = &title[..] else { panic!("expected heading") };
        assert_eq!(first.anchor.as_deref(), Some("install"));
        assert_eq!(second.anchor.as_deref(), Some("install-1"));
    }
}
