//! The HTML in markdown written for the web (a GitHub comment), as the Mac
//! reads it (`src/ui/markdown/html.rs`): pulldown decides what is HTML (so
//! code stays literal), html5ever finds the tags, quoted attributes and
//! character references, and this turns the tags the Mac draws into what
//! the builder does with them. Comments and unknown tags are dropped, their
//! text kept; `script`, `style` and `rp` are hidden, text and all.
//!
//! The phone reads a superset of the Mac's tags: also `<code>`, `<s>`,
//! `<sup>`, `<small>`, lists, `<blockquote>` and `<pre>` (whose white
//! space is kept), which the Mac drops, keeping their text.

use std::cell::RefCell;

use html5ever::tokenizer::{
    BufferQueue, Tag, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer,
};

/// What a piece of HTML does to the text around it.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Item {
    /// Text, its white space not yet collapsed.
    Text(String),
    /// `<br>`.
    Break,
    /// `<hr>`.
    Rule,
    /// A style starts (`true`) or ends.
    Style(Style, bool),
    /// `<a>` opens, with its `href`.
    LinkStart(String),
    LinkEnd,
    /// `<p>`, `<div>`, table parts, list items: the text before and after
    /// it goes in paragraphs of their own.
    Block,
    /// `<pre>` opens (`true`) or closes: its text is code, white space kept.
    Pre(bool),
    /// `<h1>` to `<h6>` open (`true`) or close.
    Heading(u8, bool),
    /// `<details>`, folded unless it has `open`.
    Details {
        open: bool,
    },
    DetailsEnd,
    Summary,
    SummaryEnd,
    /// `<img>`: its `width` and `height` in px when they're given that way.
    Picture {
        src: String,
        alt: String,
        width: Option<f32>,
        height: Option<f32>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Style {
    Bold,
    Italic,
    Strike,
    Code,
    /// `<sub>`, `<sup>`, `<small>`.
    Small,
}

/// `raw` (the HTML pulldown found, one tag or a whole HTML block) as items.
pub(super) fn translate(raw: &str) -> Vec<Item> {
    let input = BufferQueue::default();
    input.push_back(raw.into());
    let tokenizer = Tokenizer::new(Sink::default(), Default::default());
    // The sink always continues, so there's no script to come back for.
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    tokenizer.sink.items.into_inner()
}

#[derive(Default)]
struct Sink {
    items: RefCell<Vec<Item>>,
    /// Inside `script`, `style` or `rp` (ruby's fallback, which review bots
    /// fill for browsers that hide it): nothing shows until it closes.
    hidden: RefCell<Option<html5ever::LocalName>>,
}

impl TokenSink for Sink {
    type Handle = ();

    fn process_token(&self, token: Token, _line: u64) -> TokenSinkResult<()> {
        match token {
            Token::TagToken(tag) if matches!(tag.name.as_ref(), "script" | "style" | "rp") => {
                let mut hidden = self.hidden.borrow_mut();
                if tag.kind == TagKind::StartTag && hidden.is_none() {
                    *hidden = Some(tag.name);
                } else if tag.kind == TagKind::EndTag && hidden.as_ref() == Some(&tag.name) {
                    *hidden = None;
                }
            }
            _ if self.hidden.borrow().is_some() => {}
            Token::CharacterTokens(text) => {
                let mut items = self.items.borrow_mut();
                match items.last_mut() {
                    Some(Item::Text(before)) => before.push_str(&text),
                    _ => items.push(Item::Text(text.to_string())),
                }
            }
            Token::TagToken(tag) => {
                if let Some(item) = item(&tag) {
                    self.items.borrow_mut().push(item);
                }
            }
            // Comments, doctypes, nulls, the end.
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

fn item(tag: &Tag) -> Option<Item> {
    let attr = |name: &str| {
        tag.attrs.iter().find(|a| a.name.local.as_ref() == name).map(|a| a.value.as_ref())
    };
    let open = tag.kind == TagKind::StartTag;
    let name = tag.name.as_ref();
    let style = |style| Some(Item::Style(style, open));
    match name {
        "p" | "div" | "table" | "thead" | "tbody" | "tr" | "td" | "th" | "ul" | "ol" | "li"
        | "blockquote" | "center" => Some(Item::Block),
        "pre" => Some(Item::Pre(open)),
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = name[1..].parse().ok()?;
            Some(Item::Heading(level, open))
        }
        "details" if open => Some(Item::Details { open: attr("open").is_some() }),
        "details" => Some(Item::DetailsEnd),
        "summary" if open => Some(Item::Summary),
        "summary" => Some(Item::SummaryEnd),
        "img" if open => Some(Item::Picture {
            src: attr("src")?.to_owned(),
            alt: attr("alt").unwrap_or_default().to_owned(),
            width: attr("width").and_then(pixels),
            height: attr("height").and_then(pixels),
        }),
        "br" if open => Some(Item::Break),
        "hr" if open => Some(Item::Rule),
        "b" | "strong" => style(Style::Bold),
        "i" | "em" => style(Style::Italic),
        "s" | "del" | "strike" => style(Style::Strike),
        "code" | "kbd" | "tt" => style(Style::Code),
        "sub" | "sup" | "small" => style(Style::Small),
        "a" if open => Some(Item::LinkStart(attr("href").unwrap_or_default().to_owned())),
        "a" => Some(Item::LinkEnd),
        _ => None,
    }
}

/// A `width` or `height` in px (`40`, `40px`); not a percentage.
fn pixels(value: &str) -> Option<f32> {
    let value = value.trim();
    let n: f32 = value.strip_suffix("px").unwrap_or(value).trim().parse().ok()?;
    (n.is_finite() && n > 0.).then_some(n.min(8192.))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_attributes_and_references() {
        let items = translate(
            "<p align=center><a href='https://x.y/?a=1&amp;b=2'><img src=\"https://x.y/b.svg\" alt=\"a > b\" width=40 height='20px'></a></p>",
        );
        assert_eq!(
            items,
            [
                Item::Block,
                Item::LinkStart("https://x.y/?a=1&b=2".into()),
                Item::Picture {
                    src: "https://x.y/b.svg".into(),
                    alt: "a > b".into(),
                    width: Some(40.),
                    height: Some(20.),
                },
                Item::LinkEnd,
                Item::Block,
            ]
        );
    }

    #[test]
    fn comments_unknown_tags_and_hidden_text() {
        let items = translate(
            "<!-- greptile_comment -->Hi <span class=x>there</span><ruby><rp>(</rp>x<rp>)</rp></ruby><style>p{}</style>",
        );
        assert_eq!(items, [Item::Text("Hi therex".into())]);
    }

    #[test]
    fn percentages_are_not_pixels() {
        assert_eq!(pixels("50%"), None);
        assert_eq!(pixels(" 12 "), Some(12.));
        assert_eq!(pixels("-3"), None);
        assert_eq!(pixels("1e9"), Some(8192.));
    }
}
