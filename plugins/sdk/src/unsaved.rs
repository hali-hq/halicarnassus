//! Files with unsaved changes in the viewer (`hal.viewer`), which it
//! publishes on [`CHANNEL`] so the layout can mark their tabs and ask
//! before the last tab of one closes.
//!
//! One value per file: the key is its path as the viewer shows it, the
//! value a [`Draft`]. Gone once the file is saved or its changes dropped.
//! Save or drop them with `call-plugin("hal.viewer", "save" | "discard",
//! [path])`.

use std::collections::BTreeMap;

use crate::{
    DiskChange,
    json::{Persist as _, Value},
};

/// The channel: one [`Draft`] per file, keyed by path.
pub const CHANNEL: &str = "hal.viewer.unsaved/v1";
/// The plugin that publishes [`CHANNEL`].
pub const VIEWER: &str = "hal.viewer";

/// A file with unsaved changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Draft {
    /// A save is running, or was asked for and hasn't started yet.
    pub saving: bool,
    /// Why the last save failed.
    pub error: Option<String>,
    /// The file changed on disk since, or was deleted; the user decides
    /// in the viewer whether to keep their text.
    pub changed: Option<DiskChange>,
    /// How many saves were asked for with `call-plugin`: one more means
    /// the viewer has your request, so once `saving` is false again, the
    /// save is over (gone from the channel: saved).
    pub tries: u64,
}

crate::persist!(Draft { saving, error, changed, tries });
crate::persist_enum!(DiskChange { Changed, Deleted });

impl Draft {
    /// As the channel's value.
    pub fn encode(&self) -> String {
        self.to_json().to_string()
    }

    /// A channel value read back.
    pub fn decode(json: &str) -> Option<Draft> {
        Draft::from_json(&Value::parse(json)?)
    }
}

/// Every file with unsaved changes, by path.
pub fn all() -> BTreeMap<String, Draft> {
    crate::channels::published(CHANNEL, None)
        .into_iter()
        .filter(|v| v.plugin == VIEWER)
        .filter_map(|v| Some((v.key, Draft::decode(&v.value)?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let draft =
            Draft { saving: true, error: Some("read-only file".into()), changed: None, tries: 3 };
        assert_eq!(Draft::decode(&draft.encode()), Some(draft));
        let draft = Draft { changed: Some(DiskChange::Deleted), ..Draft::default() };
        assert_eq!(Draft::decode(&draft.encode()), Some(draft));
        assert_eq!(Draft::decode("{}"), Some(Draft::default()));
        assert_eq!(Draft::decode("nope"), None);
    }
}
