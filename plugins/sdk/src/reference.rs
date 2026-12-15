//! References: how plugins name the things panes show.
//!
//! A reference is a string `"<kind>:<id>"`: `thread:<id>`, `file:<path>`,
//! `terminal:<id>`, `panel:<plugin-id>/<panel>`, or a plugin's own kind (which
//! starts with its id: `me.todo:42`). [`Ref`] builds and takes them apart so
//! nobody invents formats. Use them with [`crate::mount`],
//! [`crate::host::open`], [`crate::El::draggable_reference`] and the
//! manifest's [`crate::ManifestBuilder::viewer`].

use std::fmt;

/// A parsed reference. `Display` gives the wire form back.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Ref {
    /// What sort of thing: before the first `:` (`thread`, `file`, a
    /// plugin's own kind).
    pub kind: String,
    /// Which one: everything after it.
    pub id: String,
}

impl Ref {
    /// A thread, by id.
    pub const THREAD: &'static str = "thread";
    /// A file, by absolute path.
    pub const FILE: &'static str = "file";
    /// A terminal, by the terminal plugin's id for it.
    pub const TERMINAL: &'static str = "terminal";
    /// A plugin's panel: `panel:<plugin-id>/<panel>`.
    pub const PANEL: &'static str = "panel";

    /// `<kind>:<id>`.
    pub fn new(kind: impl Into<String>, id: impl Into<String>) -> Self {
        Ref { kind: kind.into(), id: id.into() }
    }

    /// `thread:<id>`.
    pub fn thread(id: impl Into<String>) -> Self {
        Ref::new(Self::THREAD, id)
    }

    /// `file:<path>` (give it an absolute path).
    pub fn file(path: impl Into<String>) -> Self {
        Ref::new(Self::FILE, path)
    }

    /// `terminal:<id>`.
    pub fn terminal(id: impl Into<String>) -> Self {
        Ref::new(Self::TERMINAL, id)
    }

    /// `panel:<plugin-id>/<panel>`: a fixed panel. Takes the qualified name.
    pub fn panel(qualified: impl Into<String>) -> Self {
        Ref::new(Self::PANEL, qualified)
    }

    /// Split `"<kind>:<id>"` at the first `:`. `None` without a `:` or kind.
    pub fn parse(s: &str) -> Option<Self> {
        let (kind, id) = s.split_once(':')?;
        (!kind.is_empty()).then(|| Ref::new(kind, id))
    }

    /// What a view was mounted to show (`view.reference`), if anything.
    pub fn of(view: &crate::ViewInfo) -> Option<Self> {
        Self::parse(&view.reference)
    }

    /// The id, if this is a reference of `kind`.
    pub fn id_of(&self, kind: &str) -> Option<&str> {
        (self.kind == kind).then_some(self.id.as_str())
    }

    /// The wire form, `"<kind>:<id>"`.
    pub fn as_string(&self) -> String {
        self.to_string()
    }

    /// The file a `file:` id names and the line it points at:
    /// `path:<line>`, `path:<line>:<col>` (the column is ignored for now) or
    /// `path#L<line>`. The viewer opens the whole id first, in case a file
    /// has that literal name.
    pub fn file_location(reference: &str) -> (&str, Option<u64>) {
        let suffix = number_suffix(reference)
            .map(|(p, n)| number_suffix(p).unwrap_or((p, n)))
            .or_else(|| reference.rsplit_once('#').and_then(|(p, s)| Some((p, line_fragment(s)?))));
        match suffix {
            Some((path, line)) if line > 0 && !path.is_empty() => (path, Some(line)),
            _ => (reference, None),
        }
    }
}

impl fmt::Display for Ref {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.kind, self.id)
    }
}

fn line_fragment(fragment: &str) -> Option<u64> {
    let first = fragment.split_once('-').map_or(fragment, |(start, _)| start);
    first.strip_prefix('L')?.parse().ok().filter(|&n| n > 0)
}

/// A trailing `:<n>` of `reference`: what comes before it, and `n`.
fn number_suffix(reference: &str) -> Option<(&str, u64)> {
    reference.rsplit_once(':').and_then(|(p, s)| Some((p, s.parse().ok()?)))
}

impl From<Ref> for String {
    fn from(r: Ref) -> String {
        r.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_at_the_first_colon() {
        let r = Ref::parse("file:/tmp/a:b.txt").unwrap();
        assert_eq!((r.kind.as_str(), r.id.as_str()), ("file", "/tmp/a:b.txt"));
        assert_eq!(r.to_string(), "file:/tmp/a:b.txt");
        assert_eq!(Ref::parse("thread:").unwrap().id, "");
        assert!(Ref::parse("nothing").is_none());
        assert!(Ref::parse(":x").is_none());
        assert_eq!(Ref::panel("hal.sidebar/threads").to_string(), "panel:hal.sidebar/threads");
    }

    #[test]
    fn source_locations() {
        let location = Ref::file_location;
        // Markdown, as before.
        assert_eq!(location("/tmp/notes.MD:20"), ("/tmp/notes.MD", Some(20)));
        assert_eq!(location("/tmp/a.markdown#L4-L7"), ("/tmp/a.markdown", Some(4)));
        // Every other file type too, with or without a column.
        assert_eq!(location("/tmp/notes.txt:42"), ("/tmp/notes.txt", Some(42)));
        assert_eq!(location("/tmp/main.rs:10:5"), ("/tmp/main.rs", Some(10)));
        assert_eq!(location("/tmp/main.rs#L3"), ("/tmp/main.rs", Some(3)));
        // A colon in the name that isn't a line number stays in the name.
        assert_eq!(location("/tmp/a:b.txt:7"), ("/tmp/a:b.txt", Some(7)));
        // A line past the end is still a line: the view clamps it.
        assert_eq!(location("/tmp/a.txt:99999999"), ("/tmp/a.txt", Some(99_999_999)));
        for path in
            ["/tmp/a.md", "/tmp/a.md:0", "/tmp/a.md#heading", "/tmp/a:b.txt", "/tmp/a.txt:", ":3"]
        {
            assert_eq!(location(path), (path, None));
        }
    }
}
