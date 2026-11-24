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
}

impl fmt::Display for Ref {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.kind, self.id)
    }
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
}
