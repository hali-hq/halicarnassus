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
//! couple of blocks above it, so colours there (and below, as that state
//! is carried on) can be off inside a long comment or string. Scrolling
//! from the top, or within a few blocks of a saved state, is exact.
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
    textfiles::{STRIDE, Source},
    ui::theme,
};

/// Lines longer than this aren't highlighted (minified code, data): plain,
/// and the state carries on as if they were empty.
const MAX_LINE: usize = 4 << 10;
/// Code blocks bigger than this stay plain: they're done on the main
/// thread, once (about 25 ms for 16 KB).
const MAX_BLOCK_TEXT: usize = 16 << 10;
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
    ("string, markup.raw, markup.inline.raw, markup.inserted", Kind::String),
    ("constant.numeric", Kind::Number),
    ("constant, support.constant, constant.character.escape", Kind::Constant),
    ("keyword, storage, variable.language, keyword.control, markup.heading", Kind::Keyword),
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
    ("entity.other.attribute-name, support.type.property-name, meta.attribute", Kind::Attribute),
    ("variable.parameter, variable.other.member", Kind::Variable),
];

/// Load the grammars on a background thread, so the first code block or
/// file view doesn't wait for them.
pub fn warm_up() {
    let spawned = std::thread::Builder::new().name("highlight-load".into()).spawn(|| {
        syntaxes();
        highlighter();
    });
    // Not fatal: they load on first use instead.
    if let Err(err) = spawned {
        log!("[highlight] couldn't load the grammars in the background: {err}");
    }
}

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
                        foreground: Some(Color { r: kind.code(), g: 0, b: 0, a: 255 }),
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
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default();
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
        let found = set
            .find_syntax_by_token(name)
            .or_else(|| set.syntaxes().iter().find(|s| s.name.eq_ignore_ascii_case(name)))?;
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
struct Lines {
    parse: ParseState,
    highlight: HighlightState,
    /// Reusable scratch buffer for appending `'\n'` without per-line allocation.
    buf: String,
}

impl Clone for Lines {
    fn clone(&self) -> Self {
        Lines { parse: self.parse.clone(), highlight: self.highlight.clone(), buf: String::new() }
    }
}

impl Lines {
    fn new(language: Language) -> Lines {
        Lines {
            parse: ParseState::new(language.0),
            highlight: HighlightState::new(highlighter(), ScopeStack::new()),
            buf: String::new(),
        }
    }

    /// One line, without its line break; spans are offsets into it, plus
    /// `base`.
    fn line(&mut self, text: &str, base: usize, out: &mut Spans) {
        if text.len() > MAX_LINE {
            return;
        }
        // The grammars expect each line with its line break.
        self.buf.clear();
        self.buf.reserve(text.len() + 1);
        self.buf.push_str(text);
        self.buf.push('\n');
        let Ok(ops) = self.parse.parse_line(&self.buf, syntaxes()) else {
            // A rule the regex engine can't run: this line stays plain, and
            // the next is parsed with whatever state is left.
            return;
        };
        for (style, _, range) in
            RangedHighlightIterator::new(&mut self.highlight, &ops, &self.buf, highlighter())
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

/// Spans for each of `lines` (a file's first lines, in order) in
/// `language` (a name or an extension). None if it isn't a known language,
/// or the lines are too big to do at once (more than [`MAX_LINES_TEXT`]).
pub fn lines<S: AsRef<str>>(language: &str, lines: &[S]) -> Option<Vec<Spans>> {
    let size: usize = lines.iter().map(|l| l.as_ref().len()).sum();
    if size > MAX_LINES_TEXT {
        return None;
    }
    let mut state = Lines::new(Language::named(language)?);
    Some(
        lines
            .iter()
            .map(|line| {
                let mut spans = Spans::new();
                state.line(line.as_ref(), 0, &mut spans);
                spans
            })
            .collect(),
    )
}

/// The most text [`lines`] highlights at once.
const MAX_LINES_TEXT: usize = 256 << 10;

// ---- Code blocks ---------------------------------------------------------------------

/// A code block highlighted before, kept so the same text (a message drawn
/// again) or a longer one (a reply still streaming) isn't done from scratch.
struct Text {
    language: &'static str,
    text: String,
    spans: Arc<Spans>,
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
    let same_language = |t: &Text| t.language == language.name();
    if let Some(ix) = texts.iter().position(|t| same_language(t) && t.text == text)
        && let Some(entry) = texts.remove(ix)
    {
        let spans = entry.spans.clone();
        texts.push_back(entry);
        return Some(spans);
    }
    // One that starts like this text, to carry on from (every one-line block
    // does: its last line starts at 0).
    let found = texts.iter().position(|t| {
        same_language(t) && text.get(..t.resume.0).is_some_and(|start| t.text.starts_with(start))
    });
    let fresh = || Text {
        language: language.name(),
        text: String::new(),
        spans: Arc::default(),
        resume: (0, Lines::new(language), 0),
    };
    let mut entry = match found {
        // A reply still streaming: this text replaces the shorter one.
        Some(ix) if text.starts_with(texts[ix].text.as_str()) => {
            texts.remove(ix).unwrap_or_else(fresh)
        }
        // Another block that starts the same way, both still shown: carry
        // on from its state but keep it, or the two would push each other
        // out every frame.
        Some(ix) if texts[ix].resume.0 > 0 => {
            let other = &texts[ix];
            Text {
                language: other.language,
                text: String::new(),
                spans: other.spans.clone(),
                resume: other.resume.clone(),
            }
        }
        _ => fresh(),
    };
    let (mut at, mut lines, before) = entry.resume.clone();
    let mut spans = Arc::unwrap_or_clone(std::mem::take(&mut entry.spans));
    spans.truncate(before);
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
    text.clone_into(&mut entry.text);
    entry.spans = Arc::new(spans);
    let result = entry.spans.clone();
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
    inner: Arc<Mutex<Inner>>,
}

struct Inner {
    /// The text: the file, or a draft's (replaced at each edit).
    source: Source,
    /// The state at the start of block `n`, for blocks passed so far (at
    /// most [`MAX_STATES`], the ones nearest the last block asked for).
    states: BTreeMap<u64, Lines>,
    /// Highlighted blocks: spans per line, and how many lines the block had
    /// (a block at the end of a growing file is done again once it has more).
    blocks: HashMap<u64, (usize, Arc<[Spans]>)>,
    /// Blocks from before a draft's edit, shown until they're done again
    /// (rather than plain text at every key).
    stale: HashMap<u64, Arc<[Spans]>>,
    /// Least recently used first, for evicting.
    order: VecDeque<u64>,
    /// Blocks asked for and not done yet, the latest last; only the last
    /// few are kept, so a fast scroll doesn't queue every block it passed.
    wanted: Vec<u64>,
    /// A thread is working through `wanted`.
    working: bool,
    /// Bumped when what's cached is dropped (the file grew or was
    /// reopened): the worker throws away a result from before.
    epoch: u64,
    /// The file's `changes()` when the cache was last checked.
    seen: (u64, u64),
    /// Lines the cached blocks cover (the end of the furthest one).
    covered: u64,
    /// The view is gone: the worker stops.
    dropped: bool,
}

/// Blocks waiting to be highlighted, at most.
const MAX_WANTED: usize = 4;
/// Saved states kept, at most (each is a few KB).
const MAX_STATES: usize = 2048;

impl FileHighlights {
    pub fn new(language: Language, source: Source) -> FileHighlights {
        let inner = Inner {
            source,
            states: BTreeMap::new(),
            blocks: HashMap::new(),
            stale: HashMap::new(),
            order: VecDeque::new(),
            wanted: Vec::new(),
            working: false,
            epoch: 0,
            seen: (0, 0),
            covered: 0,
            dropped: false,
        };
        FileHighlights { language, inner: Arc::new(Mutex::new(inner)) }
    }

    /// Read from `source` from now on, keeping what's done (a draft loaded
    /// with the file's text, or dropped once saved).
    pub fn set_source(&self, source: Source) {
        self.inner.lock().unwrap().source = source;
    }

    /// The text from `line` on changed (to `source`'s): the blocks from
    /// that line's down, and the states after it, are done again; work
    /// started before can't store its result.
    pub fn invalidate_from(&self, line: u64, source: Source) {
        let mut inner = self.inner.lock().unwrap();
        let block = line / STRIDE;
        inner.source = source;
        inner.states.retain(|b, _| *b <= block);
        let edited: Vec<u64> = inner.blocks.keys().copied().filter(|b| *b >= block).collect();
        for b in edited {
            if let Some((_, spans)) = inner.blocks.remove(&b) {
                inner.stale.insert(b, spans);
            }
        }
        // Only the blocks nearest the edit stay, as many as are cached.
        while inner.stale.len() > CACHED_BLOCKS {
            let far = inner.stale.keys().copied().max_by_key(|b| b.abs_diff(block));
            if let Some(far) = far {
                inner.stale.remove(&far);
            }
        }
        inner.order.retain(|b| *b < block);
        inner.covered = inner.covered.min(block * STRIDE);
        inner.epoch += 1;
    }

    pub fn language(&self) -> Language {
        self.language
    }

    /// Spans for each line of block `n`, if they're ready; if not, they're
    /// asked for (see [`Self::pending`]).
    pub fn block(&self, n: u64) -> Option<Arc<[Spans]>> {
        let mut inner = self.inner.lock().unwrap();
        forget_stale(&mut inner);
        let have = inner.source.line_count().saturating_sub(n * STRIDE).min(STRIDE);
        if let Some((lines, spans)) = inner.blocks.get(&n)
            && *lines as u64 == have
        {
            let spans = spans.clone();
            inner.order.retain(|b| *b != n);
            inner.order.push_back(n);
            return Some(spans);
        }
        inner.wanted.retain(|b| *b != n);
        inner.wanted.push(n);
        let excess = inner.wanted.len().saturating_sub(MAX_WANTED);
        inner.wanted.drain(..excess);
        if !inner.working {
            inner.working = true;
            let (language, shared) = (self.language, self.inner.clone());
            let spawned = std::thread::Builder::new()
                .name("highlight".into())
                .spawn(move || work(language, &shared));
            if spawned.is_err() {
                inner.working = false;
                inner.wanted.clear();
            }
        }
        inner.stale.get(&n).cloned()
    }

    /// Blocks asked for are still being highlighted.
    pub fn pending(&self) -> bool {
        !self.inner.lock().unwrap().wanted.is_empty()
    }
}

/// The file grew (the block its old last line was in, and those after, are
/// done again: that line may have been partly written) or was reopened
/// (everything is). A draft's edits say themselves (`invalidate_from`).
fn forget_stale(inner: &mut Inner) {
    let now = match &inner.source {
        Source::Disk(file) => file.changes(),
        Source::Draft(_) => return,
    };
    if now == inner.seen {
        return;
    }
    if now.0 == inner.seen.0 {
        let last = inner.covered.saturating_sub(1) / STRIDE;
        inner.states.retain(|b, _| *b <= last);
        inner.blocks.retain(|b, _| *b < last);
        inner.order.retain(|b| *b < last);
        inner.covered = inner.covered.min(last * STRIDE);
    } else {
        inner.states.clear();
        inner.blocks.clear();
        inner.order.clear();
        inner.covered = 0;
    }
    inner.seen = now;
    inner.epoch += 1;
}

impl Drop for FileHighlights {
    fn drop(&mut self) {
        let mut inner = self.inner.lock().unwrap();
        inner.dropped = true;
        inner.wanted.clear();
    }
}

/// The background thread: highlight the blocks asked for, latest first.
fn work(language: Language, shared: &Mutex<Inner>) {
    loop {
        let (n, start, mut lines, epoch, file) = {
            let mut inner = shared.lock().unwrap();
            let next = if inner.dropped { None } else { inner.wanted.last().copied() };
            let Some(n) = next else {
                inner.working = false;
                return;
            };
            // From the nearest saved state if it's close, else fresh a
            // little above (the colours may be off until it settles).
            let (start, lines) = match inner.states.range(..=n).next_back() {
                Some((&k, state)) if n - k <= CATCH_UP_BLOCKS => (k, state.clone()),
                _ if n <= CATCH_UP_BLOCKS => (0, Lines::new(language)),
                _ => (n - FRESH_BLOCKS, Lines::new(language)),
            };
            (n, start, lines, inner.epoch, inner.source.clone())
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
            // The file changed meanwhile (or the view went): drop this one.
            if inner.epoch != epoch || inner.dropped {
                inner.wanted.retain(|x| *x != n);
                break;
            }
            if texts.len() as u64 == STRIDE {
                inner.states.insert(b + 1, lines.clone());
                trim_states(&mut inner.states, n);
            }
            inner.covered = inner.covered.max(b * STRIDE + texts.len() as u64);
            inner.blocks.insert(b, (texts.len(), Arc::from(spans)));
            inner.stale.remove(&b);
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

/// Keep at most [`MAX_STATES`] saved states: those nearest block `near`.
fn trim_states(states: &mut BTreeMap<u64, Lines>, near: u64) {
    while states.len() > MAX_STATES {
        let (Some((&first, _)), Some((&last, _))) =
            (states.first_key_value(), states.last_key_value())
        else {
            return;
        };
        let far = if near.abs_diff(first) >= near.abs_diff(last) { first } else { last };
        states.remove(&far);
    }
}

/// Tabs as 4 spaces, as the file view draws them (text runs don't lay out
/// tab stops), so spans line up with what's drawn.
pub fn expand_tabs(text: &str) -> String {
    if text.contains('\t') { text.replace('\t', "    ") } else { text.to_owned() }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;
    use crate::textfiles::TextFile;

    fn kinds(text: &str, spans: &Spans) -> Vec<(String, Kind)> {
        spans.iter().map(|(r, k)| (text[r.clone()].to_owned(), *k)).collect()
    }

    #[test]
    fn highlights_rust() {
        let text = "// hi\nfn main() { let x = \"s\\n\"; 42 }";
        let spans = code("rust", text).unwrap();
        let found = kinds(text, &spans);
        assert!(found.contains(&("// hi".into(), Kind::Comment)), "{found:?}");
        assert!(found.contains(&("fn".into(), Kind::Keyword)), "{found:?}");
        assert!(found.contains(&("main".into(), Kind::Function)), "{found:?}");
        assert!(found.contains(&("42".into(), Kind::Number)), "{found:?}");
        assert!(found.contains(&("\\n".into(), Kind::Constant)), "{found:?}");
        assert!(found.iter().any(|(t, k)| t.starts_with('"') && *k == Kind::String), "{found:?}");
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
        assert!(found.contains(&("# note that".into(), Kind::Comment)), "{found:?}");
        assert!(found.iter().any(|(t, k)| t == "\"z\"" && *k == Kind::String), "{found:?}");
    }

    #[test]
    fn blocks_shown_together_stay_cached() {
        // Two one-line blocks, and two that start alike, drawn in turn as a
        // transcript is: each is done once, then comes from the cache.
        let blocks = [
            "let one_line_a = 1;",
            "let one_line_b = 2;",
            "fn alike() {}\nlet c = 3;",
            "fn alike() {}\nlet d = 4;",
        ];
        let first: Vec<Arc<Spans>> = blocks.iter().map(|b| code("rust", b).unwrap()).collect();
        for _ in 0..2 {
            for (block, spans) in blocks.iter().zip(&first) {
                assert!(Arc::ptr_eq(spans, &code("rust", block).unwrap()), "{block}");
            }
        }
        // Carried on from the other's state, and right.
        let found = kinds(blocks[3], &first[3]);
        assert!(found.contains(&("fn".into(), Kind::Keyword)), "{found:?}");
        assert!(found.contains(&("4".into(), Kind::Number)), "{found:?}");
    }

    #[test]
    fn finds_languages() {
        assert_eq!(Language::detect(Path::new("/a/b.rs"), "").map(Language::name), Some("Rust"));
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

    fn temp(name: &str, contents: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("hal-highlight-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }

    /// Wait for `f` to give something (indexing and highlighting are on
    /// other threads).
    fn eventually<T>(what: &str, f: impl Fn() -> Option<T>) -> T {
        for _ in 0..500 {
            if let Some(t) = f() {
                return t;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("{what} didn't happen");
    }

    fn kinds_of(spans: &Spans, text: &str) -> Vec<(String, Kind)> {
        kinds(text, spans)
    }

    #[test]
    fn highlights_a_file_in_blocks() {
        let mut text = String::new();
        for i in 0..600 {
            text.push_str(if i % 2 == 0 { "// note\n" } else { "let x = 1;\n" });
        }
        let file = TextFile::open(&temp("blocks.rs", &text)).unwrap();
        eventually("indexing", || file.is_indexed().then_some(()));
        let language = Language::detect(file.path(), "").unwrap();
        let highlights = FileHighlights::new(language, Source::Disk(file));
        let first = eventually("block 0", || highlights.block(0));
        assert_eq!(first.len(), STRIDE as usize);
        assert_eq!(kinds_of(&first[0], "// note"), [("// note".to_owned(), Kind::Comment)]);
        assert!(kinds_of(&first[1], "let x = 1;").contains(&("let".to_owned(), Kind::Keyword)));
        // The last block: 600 - 512 lines.
        let last = eventually("block 2", || highlights.block(2));
        assert_eq!(last.len(), 88);
        assert!(!highlights.pending());
    }

    #[test]
    fn redoes_a_draft_from_the_edited_line() {
        let text: String =
            (0..600).map(|i| if i % 2 == 0 { "// note\n" } else { "let x = 1;\n" }).collect();
        let rope = ropey::Rope::from_str(&text);
        let highlights =
            FileHighlights::new(Language::named("rust").unwrap(), Source::Draft(rope.clone()));
        let first = eventually("block 0", || highlights.block(0));
        eventually("block 2", || highlights.block(2));
        // Line 300 (in block 1) opens a comment that runs to the end.
        let mut edited = rope;
        edited.insert(edited.line_to_char(300), "/*");
        highlights.invalidate_from(300, Source::Draft(edited));
        assert!(Arc::ptr_eq(&first, &highlights.block(0).unwrap()), "above the edit: kept");
        assert!(highlights.block(2).is_some(), "the old colours until it's done again");
        let after =
            eventually("block 2 again", || highlights.block(2).filter(|_| !highlights.pending()));
        assert_eq!(kinds_of(&after[1], "let x = 1;"), [("let x = 1;".to_owned(), Kind::Comment)]);
    }

    #[test]
    fn keeps_old_colours_only_for_the_blocks_nearest_an_edit() {
        let rope = ropey::Rope::from_str("x\n");
        let highlights =
            FileHighlights::new(Language::named("rust").unwrap(), Source::Draft(rope.clone()));
        let blocks = CACHED_BLOCKS as u64 * 3;
        {
            let mut inner = highlights.inner.lock().unwrap();
            inner.dropped = true; // no worker
            for b in 0..blocks {
                inner.stale.insert(b, Arc::from(Vec::new()));
            }
        }
        highlights.invalidate_from(blocks / 2 * STRIDE, Source::Draft(rope));
        let kept: Vec<u64> = highlights.inner.lock().unwrap().stale.keys().copied().collect();
        assert_eq!(kept.len(), CACHED_BLOCKS);
        let (near, far) = (blocks / 2, blocks / 2 + CACHED_BLOCKS as u64);
        assert!(kept.contains(&near) && !kept.contains(&far));
    }

    #[test]
    fn redoes_the_end_of_a_growing_file() {
        let path = temp("grow.rs", "fn a() {}\n/* open");
        let file = TextFile::open(&path).unwrap();
        eventually("indexing", || file.is_indexed().then_some(()));
        let highlights =
            FileHighlights::new(Language::named("rust").unwrap(), Source::Disk(file.clone()));
        let before = eventually("block 0", || highlights.block(0));
        assert_eq!(before.len(), 2);
        // The comment closes, and a line after it is code again.
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b" ed */\nfn b() {}\n")
            .unwrap();
        // The file watcher wakes it in the app.
        file.wake();
        let after = eventually("the grown block", || highlights.block(0).filter(|b| b.len() == 3));
        assert_eq!(
            kinds_of(&after[1], "/* open ed */"),
            [("/* open ed */".to_owned(), Kind::Comment)]
        );
        assert!(
            kinds_of(&after[2], "fn b() {}").contains(&("fn".to_owned(), Kind::Keyword)),
            "{:?}",
            after[2]
        );
    }

    #[test]
    fn keeps_the_states_near_where_it_works() {
        let lines = Lines::new(Language::named("rust").unwrap());
        let mut states: BTreeMap<u64, Lines> =
            (0..MAX_STATES as u64 + 10).map(|b| (b, lines.clone())).collect();
        trim_states(&mut states, 5);
        assert_eq!(states.len(), MAX_STATES);
        assert!(states.contains_key(&0) && !states.contains_key(&(MAX_STATES as u64 + 9)));
    }

    #[test]
    fn leaves_long_lines_plain() {
        let long = format!("let x = \"{}\";", "a".repeat(MAX_LINE));
        assert!(code("rust", &long).unwrap().is_empty());
    }

    #[test]
    fn lines_reuses_scratch_buffer_and_clones_empty() {
        let mut lines = Lines::new(Language::named("rust").unwrap());
        let mut spans = Spans::new();
        lines.line("let x = 1;", 0, &mut spans);
        let cap = lines.buf.capacity();
        assert!(cap >= "let x = 1;\n".len());
        lines.line("let y = 2;", 0, &mut spans);
        assert_eq!(lines.buf.capacity(), cap);
        // Saved states cloned into BTreeMap do not retain scratch capacity.
        let saved = lines.clone();
        assert_eq!(saved.buf.capacity(), 0);
    }
}
