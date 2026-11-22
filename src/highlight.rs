//! Syntax highlighting, for file views and code blocks.
//!
//! Grammars are Sublime Text / TextMate syntaxes run by `syntect`: its
//! defaults plus bat's extras from `two-face` (TypeScript, TOML, Dockerfile…),
//! with the pure-Rust regex engine. They're data, so more languages are
//! grammar files, not code.
//!
//! syntect works line by line, carrying a parse state from each line to the
//! next. That suits huge files: [`FileHighlights`] keeps the state at the
//! start of every [`STRIDE`]-line block it has passed, highlights the blocks
//! a view asks for on a background thread, and caches them. A block far from
//! any saved state (a jump deep into a big file) starts from a fresh state a
//! couple of blocks above it, so colours there can be off inside a long
//! comment or string; everything reached by scrolling is exact.
//!
//! Colours aren't syntect's: scopes map to a handful of kinds ([`Kind`]),
//! each a theme token (`syntax-keyword`…), so code follows the app's theme.
//! The mapping is a syntect theme whose "colours" are kind numbers, so
//! syntect's scope-selector matching (most specific wins) does the work.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    ops::Range,
    path::Path,
    str::FromStr,
    sync::{Arc, LazyLock, Mutex},
};

use gpui::Hsla;
use syntect::{
    highlighting::{
        Color, HighlightState, Highlighter, RangedHighlightIterator, ScopeSelectors, StyleModifier,
        Theme, ThemeItem, ThemeSettings,
    },
    parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet},
};

use crate::{
    textfiles::{STRIDE, TextFile},
    ui::theme,
};

/// Lines longer than this aren't highlighted (minified code, data): plain,
/// and the state carries on as if they were empty.
const MAX_LINE: usize = 4 << 10;
/// Code blocks bigger than this stay plain.
const MAX_BLOCK_TEXT: usize = 32 << 10;
/// Code blocks remembered, so re-rendering a message doesn't redo them.
const CACHED_TEXTS: usize = 64;
/// Blocks of a file kept highlighted.
const CACHED_BLOCKS: usize = 48;
/// How far back (in blocks) a file view's highlighting goes for a saved
/// state before starting fresh; and where it starts fresh, above the block.
const CATCH_UP_BLOCKS: u64 = 8;
const FRESH_BLOCKS: u64 = 2;

/// What a piece of code is, for its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Comment,
    Keyword,
    Operator,
    String,
    Number,
    Constant,
    Function,
    Type,
    Tag,
    Attribute,
    Variable,
}

impl Kind {
    const ALL: [Kind; 11] = [
        Kind::Comment,
        Kind::Keyword,
        Kind::Operator,
        Kind::String,
        Kind::Number,
        Kind::Constant,
        Kind::Function,
        Kind::Type,
        Kind::Tag,
        Kind::Attribute,
        Kind::Variable,
    ];

    /// Its theme colour.
    pub fn color(self) -> Hsla {
        match self {
            Kind::Comment => theme::syntax_comment(),
            Kind::Keyword => theme::syntax_keyword(),
            Kind::Operator => theme::syntax_operator(),
            Kind::String => theme::syntax_string(),
            Kind::Number => theme::syntax_number(),
            Kind::Constant => theme::syntax_constant(),
            Kind::Function => theme::syntax_function(),
            Kind::Type => theme::syntax_type(),
            Kind::Tag => theme::syntax_tag(),
            Kind::Attribute => theme::syntax_attribute(),
            Kind::Variable => theme::syntax_variable(),
        }
    }

    /// Kinds travel through syntect as the red channel of a colour, from 1.
    fn code(self) -> u8 {
        Kind::ALL
            .iter()
            .position(|k| *k == self)
            .and_then(|ix| u8::try_from(ix + 1).ok())
            .unwrap_or(0)
    }

    fn from_code(code: u8) -> Option<Kind> {
        Kind::ALL.get(usize::from(code).checked_sub(1)?).copied()
    }
}

/// Which scopes are which kind. syntect picks the most specific selector
/// that matches, so `constant.character.escape` inside a string wins over
/// `string`.
const SCOPES: &[(&str, Kind)] = &[
    ("comment", Kind::Comment),
    (
        "string, markup.raw, markup.inline.raw, markup.inserted",
        Kind::String,
    ),
    ("constant.numeric", Kind::Number),
    (
        "constant, support.constant, constant.character.escape",
        Kind::Constant,
    ),
    (
        "keyword, storage, variable.language, keyword.control, markup.heading",
        Kind::Keyword,
    ),
    ("keyword.operator", Kind::Operator),
    (
        "entity.name.function, support.function, variable.function, meta.function-call entity.name, \
         markup.underline.link, string.other.link",
        Kind::Function,
    ),
    (
        "entity.name, entity.name.type, entity.name.class, entity.name.struct, entity.name.enum, \
         entity.name.trait, entity.name.interface, support.type, support.class, entity.other.inherited-class, \
         storage.type.numeric, storage.type.primitive",
        Kind::Type,
    ),
    ("entity.name.tag, markup.deleted", Kind::Tag),
    (
        "entity.other.attribute-name, support.type.property-name, meta.attribute",
        Kind::Attribute,
    ),
    ("variable.parameter, variable.other.member", Kind::Variable),
];

/// The grammars, loaded on first use (tens of ms).
fn syntaxes() -> &'static SyntaxSet {
    static SET: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);
    &SET
}

fn highlighter() -> &'static Highlighter<'static> {
    static THEME: LazyLock<Theme> = LazyLock::new(|| Theme {
        name: Some("kinds".into()),
        author: None,
        settings: ThemeSettings::default(),
        scopes: SCOPES
            .iter()
            .filter_map(|(selectors, kind)| {
                Some(ThemeItem {
                    scope: ScopeSelectors::from_str(selectors).ok()?,
                    style: StyleModifier {
                        foreground: Some(Color {
                            r: kind.code(),
                            g: 0,
                            b: 0,
                            a: 255,
                        }),
                        background: None,
                        font_style: None,
                    },
                })
            })
            .collect(),
    });
    static HIGHLIGHTER: LazyLock<Highlighter<'static>> = LazyLock::new(|| Highlighter::new(&THEME));
    &HIGHLIGHTER
}

/// A language, by the grammar's name ("Rust").
#[derive(Clone, Copy)]
pub struct Language(&'static SyntaxReference);

impl Language {
    pub fn name(self) -> &'static str {
        &self.0.name
    }

    /// The language for a file: by its name or extension, else its first
    /// line (a `#!` or `<?xml`). Plain text gets none.
    pub fn detect(path: &Path, first_line: &str) -> Option<Language> {
        let set = syntaxes();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();
        let found = set
            .find_syntax_by_extension(name)
            .or_else(|| set.find_syntax_by_extension(ext))
            .or_else(|| set.find_syntax_by_extension(&ext.to_ascii_lowercase()))
            .or_else(|| set.find_syntax_by_first_line(first_line))?;
        Language::useful(found)
    }

    /// A language by name or file extension, any case: "rust", "rs", "TypeScript".
    pub fn named(name: &str) -> Option<Language> {
        let set = syntaxes();
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        let found = set.find_syntax_by_token(name).or_else(|| {
            set.syntaxes()
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case(name))
        })?;
        Language::useful(found)
    }

    /// Every language's name, sorted, for pickers.
    pub fn all() -> Vec<&'static str> {
        let mut names: Vec<&'static str> = syntaxes()
            .syntaxes()
            .iter()
            .filter(|s| !s.hidden && s.name != "Plain Text")
            .map(|s| s.name.as_str())
            .collect();
        names.sort_by_key(|n| n.to_ascii_lowercase());
        names.dedup();
        names
    }

    fn useful(syntax: &'static SyntaxReference) -> Option<Language> {
        (syntax.name != "Plain Text").then_some(Language(syntax))
    }
}

/// Coloured ranges (byte offsets) of a line or text, in order, not
/// overlapping; what's not in one is plain.
pub type Spans = Vec<(Range<usize>, Kind)>;

/// Highlights line after line, carrying the state.
#[derive(Clone)]
struct Lines {
    parse: ParseState,
    highlight: HighlightState,
}

impl Lines {
    fn new(language: Language) -> Lines {
        Lines {
            parse: ParseState::new(language.0),
            highlight: HighlightState::new(highlighter(), ScopeStack::new()),
        }
    }

    /// One line, without its line break; spans are offsets into it, plus
    /// `base`.
    fn line(&mut self, text: &str, base: usize, out: &mut Spans) {
        if text.len() > MAX_LINE {
            return;
        }
        // The grammars expect each line with its line break.
        let mut owned = String::with_capacity(text.len() + 1);
        owned.push_str(text);
        owned.push('\n');
        let Ok(ops) = self.parse.parse_line(&owned, syntaxes()) else {
            // A grammar the regex engine can't run: plain from here on.
            return;
        };
        for (style, _, range) in
            RangedHighlightIterator::new(&mut self.highlight, &ops, &owned, highlighter())
        {
            let end = range.end.min(text.len());
            if range.start >= end {
                continue;
            }
            if let Some(kind) = Kind::from_code(style.foreground.r) {
                let range = base + range.start..base + end;
                // Neighbours of one kind become one span.
                match out.last_mut() {
                    Some((last, k)) if *k == kind && last.end == range.start => {
                        last.end = range.end
                    }
                    _ => out.push((range, kind)),
                }
            }
        }
    }
}

// ---- Code blocks ---------------------------------------------------------------------

/// A code block highlighted before, kept so the same text (a message drawn
/// again) or a longer one (a reply still streaming) isn't done from scratch.
struct Text {
    language: &'static str,
    text: String,
    spans: Spans,
    /// Where the last line starts, the state there and the spans before it:
    /// a text that starts with everything before the last line carries on
    /// from here.
    resume: (usize, Lines, usize),
}

/// Spans for a whole code block in `language` (a name or an extension, as
/// a fence gives it). None if it isn't a known language or the text is too
/// big.
pub fn code(language: &str, text: &str) -> Option<Arc<Spans>> {
    static TEXTS: LazyLock<Mutex<VecDeque<Text>>> = LazyLock::new(Default::default);
    if text.len() > MAX_BLOCK_TEXT {
        return None;
    }
    let language = Language::named(language)?;
    let mut texts = TEXTS.lock().unwrap();
    let found = texts.iter().position(|t| {
        t.language == language.name()
            && text
                .get(..t.resume.0)
                .is_some_and(|start| t.text.starts_with(start))
    });
    let mut entry = match found.and_then(|ix| texts.remove(ix)) {
        Some(entry) if entry.text == text => {
            let spans = Arc::new(entry.spans.clone());
            texts.push_back(entry);
            return Some(spans);
        }
        Some(mut entry) => {
            entry.spans.truncate(entry.resume.2);
            entry
        }
        None => Text {
            language: language.name(),
            text: String::new(),
            spans: Vec::new(),
            resume: (0, Lines::new(language), 0),
        },
    };
    let (mut at, mut lines, _) = entry.resume.clone();
    let mut spans = std::mem::take(&mut entry.spans);
    // `at` and `end` are always just after or at a line break (ASCII), or
    // the text's ends, so slicing there never splits a character.
    loop {
        let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
        let last = end == text.len();
        if last {
            // The last line may still grow: remember the state before it.
            entry.resume = (at, lines.clone(), spans.len());
        }
        lines.line(&text[at..end], at, &mut spans);
        if last {
            break;
        }
        at = end + 1;
    }
    entry.text = text.to_owned();
    entry.spans = spans;
    let result = Arc::new(entry.spans.clone());
    texts.push_back(entry);
    if texts.len() > CACHED_TEXTS {
        texts.pop_front();
    }
    Some(result)
}

// ---- Files ---------------------------------------------------------------------------

/// Highlighting for one file view: blocks of [`STRIDE`] lines, done on a
/// background thread as the view asks for them.
pub struct FileHighlights {
    language: Language,
    file: Arc<TextFile>,
    inner: Arc<Mutex<Inner>>,
}

#[derive(Default)]
struct Inner {
    /// The state at the start of block `n`, for blocks passed so far.
    states: BTreeMap<u64, Lines>,
    /// Highlighted blocks: spans per line, and how many lines the block had
    /// (a block at the end of a growing file is done again once it has more).
    blocks: HashMap<u64, (usize, Arc<Vec<Spans>>)>,
    /// Least recently used first, for evicting.
    order: VecDeque<u64>,
    /// Blocks asked for and not done yet.
    wanted: Vec<u64>,
    /// A thread is working through `wanted`.
    working: bool,
    /// The file's reopen count and generation when this was filled.
    seen: (u64, u64),
    /// Lines the file had then.
    lines: u64,
}

impl FileHighlights {
    pub fn new(language: Language, file: Arc<TextFile>) -> FileHighlights {
        FileHighlights {
            language,
            file,
            inner: Arc::default(),
        }
    }

    pub fn language(&self) -> Language {
        self.language
    }

    /// Spans for each line of block `n`, if they're ready; if not, they're
    /// asked for (see [`Self::pending`]).
    pub fn block(&self, n: u64) -> Option<Arc<Vec<Spans>>> {
        let mut inner = self.inner.lock().unwrap();
        self.forget_stale(&mut inner);
        let have = self
            .file
            .line_count()
            .saturating_sub(n * STRIDE)
            .min(STRIDE);
        if let Some((lines, spans)) = inner.blocks.get(&n)
            && *lines as u64 == have
        {
            let spans = spans.clone();
            inner.order.retain(|b| *b != n);
            inner.order.push_back(n);
            return Some(spans);
        }
        if !inner.wanted.contains(&n) {
            inner.wanted.push(n);
        }
        if !inner.working {
            inner.working = true;
            let (language, file, shared) = (self.language, self.file.clone(), self.inner.clone());
            let spawned = std::thread::Builder::new()
                .name("highlight".into())
                .spawn(move || work(language, &file, &shared));
            if spawned.is_err() {
                inner.working = false;
                inner.wanted.clear();
            }
        }
        None
    }

    /// Blocks asked for are still being highlighted.
    pub fn pending(&self) -> bool {
        !self.inner.lock().unwrap().wanted.is_empty()
    }

    /// The file grew (blocks from its old end on are done again) or was
    /// reopened (everything is).
    fn forget_stale(&self, inner: &mut Inner) {
        let now = self.file.changes();
        if now == inner.seen {
            return;
        }
        let lines = self.file.line_count();
        if now.0 != inner.seen.0 {
            inner.states.clear();
            inner.blocks.clear();
            inner.order.clear();
        } else {
            let from = inner.lines / STRIDE;
            inner.states.retain(|b, _| *b <= from);
            inner.blocks.retain(|b, _| *b < from);
            inner.order.retain(|b| *b < from);
        }
        inner.seen = now;
        inner.lines = lines;
    }
}

/// The background thread: highlight the blocks asked for, newest first.
fn work(language: Language, file: &TextFile, shared: &Mutex<Inner>) {
    loop {
        let (n, start, mut lines) = {
            let mut inner = shared.lock().unwrap();
            let Some(n) = inner.wanted.pop() else {
                inner.working = false;
                return;
            };
            // From the nearest saved state if it's close, else fresh a
            // little above (the colours may be off until it settles).
            match inner.states.range(..=n).next_back() {
                Some((&k, state)) if n - k <= CATCH_UP_BLOCKS => (n, k, state.clone()),
                _ if n <= CATCH_UP_BLOCKS => (n, 0, Lines::new(language)),
                _ => (n, n - FRESH_BLOCKS, Lines::new(language)),
            }
        };
        for b in start..=n {
            let texts = file.block(b);
            let mut spans = Vec::with_capacity(texts.len());
            for text in texts.iter() {
                let mut line = Vec::new();
                lines.line(&expand_tabs(text), 0, &mut line);
                spans.push(line);
            }
            let mut inner = shared.lock().unwrap();
            if texts.len() as u64 == STRIDE {
                inner.states.insert(b + 1, lines.clone());
            }
            inner.blocks.insert(b, (texts.len(), Arc::new(spans)));
            inner.order.retain(|x| *x != b);
            inner.order.push_back(b);
            while inner.order.len() > CACHED_BLOCKS {
                if let Some(old) = inner.order.pop_front() {
                    inner.blocks.remove(&old);
                }
            }
            inner.wanted.retain(|x| *x != b);
        }
    }
}

/// Tabs as 4 spaces, as the file view draws them (text runs don't lay out
/// tab stops), so spans line up with what's drawn.
pub fn expand_tabs(text: &str) -> String {
    if text.contains('\t') {
        text.replace('\t', "    ")
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str, spans: &Spans) -> Vec<(String, Kind)> {
        spans
            .iter()
            .map(|(r, k)| (text[r.clone()].to_owned(), *k))
            .collect()
    }

    #[test]
    fn highlights_rust() {
        let text = "// hi\nfn main() { let x = \"s\\n\"; 42 }";
        let spans = code("rust", text).unwrap();
        let found = kinds(text, &spans);
        assert!(
            found.contains(&("// hi".into(), Kind::Comment)),
            "{found:?}"
        );
        assert!(found.contains(&("fn".into(), Kind::Keyword)), "{found:?}");
        assert!(
            found.contains(&("main".into(), Kind::Function)),
            "{found:?}"
        );
        assert!(found.contains(&("42".into(), Kind::Number)), "{found:?}");
        assert!(found.contains(&("\\n".into(), Kind::Constant)), "{found:?}");
        assert!(
            found
                .iter()
                .any(|(t, k)| t.starts_with('"') && *k == Kind::String),
            "{found:?}"
        );
    }

    #[test]
    fn carries_on_as_a_block_grows() {
        let first = "x = 1\n# note";
        let a = code("python", first).unwrap();
        let more = "x = 1\n# note that\ny = \"z\"";
        let b = code("py", more).unwrap();
        assert_eq!(code("python", more).unwrap(), b);
        assert_eq!(a[0], b[0]);
        let found = kinds(more, &b);
        assert!(
            found.contains(&("# note that".into(), Kind::Comment)),
            "{found:?}"
        );
        assert!(
            found
                .iter()
                .any(|(t, k)| t == "\"z\"" && *k == Kind::String),
            "{found:?}"
        );
    }

    #[test]
    fn finds_languages() {
        assert_eq!(
            Language::detect(Path::new("/a/b.rs"), "").map(Language::name),
            Some("Rust")
        );
        assert_eq!(
            Language::detect(Path::new("/a/x.ts"), "").map(Language::name),
            Some("TypeScript")
        );
        assert_eq!(
            Language::detect(Path::new("/a/Dockerfile"), "").map(Language::name),
            Some("Dockerfile")
        );
        assert_eq!(
            Language::detect(Path::new("/a/run"), "#!/bin/bash").map(Language::name),
            Some("Bourne Again Shell (bash)")
        );
        assert!(Language::detect(Path::new("/a/notes.txt"), "hello").is_none());
        assert_eq!(Language::named("TOML").map(Language::name), Some("TOML"));
        assert!(Language::named("klingon").is_none());
        assert!(Language::all().contains(&"Rust"));
    }

    #[test]
    fn leaves_long_lines_plain() {
        let long = format!("let x = \"{}\";", "a".repeat(MAX_LINE));
        assert!(code("rust", &long).unwrap().is_empty());
    }
}
