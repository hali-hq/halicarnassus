//! Scroll positions across a restart in place (see `crate::handoff`).
//!
//! A plugin's lists and scrolling boxes keep their position in the host's
//! view (`view::PluginView`), which a restart starts over: a transcript the
//! user had scrolled up in came back at its end. The old build lists where
//! each scrolled one was, the new build puts it back once its view draws it
//! with the rows (or the content) to scroll to.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use gpui::{App, Pixels, Point, point, px};

/// How long a position waits for its rows (or its content) to be there.
const WAIT: Duration = Duration::from_secs(5);

/// A list or box scrolled away from where it starts, as handed to the next
/// build. Which one: its plugin view (plugin, surface, what it shows) and its
/// id in it.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ScrollHandoff {
    pub plugin: String,
    pub surface: String,
    pub reference: String,
    pub id: String,
    pub at: ScrollAt,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ScrollAt {
    /// A list: the row at the top, by its key, and how far down into it.
    List { row: String, offset: f32 },
    /// A box: its scroll offset (negative when scrolled, as GPUI has it).
    Box { x: f32, y: f32 },
}

/// A position to put back, until it's done or given up on.
pub struct Pending<T> {
    pub at: T,
    until: Instant,
}

impl<T> Pending<T> {
    fn new(at: T) -> Self {
        Self { at, until: Instant::now() + WAIT }
    }

    pub fn expired(&self) -> bool {
        Instant::now() > self.until
    }
}

type Key = (String, String, String, String);

/// Positions handed over by the previous build, taken as their lists and
/// boxes are made.
static RESTORED: LazyLock<Mutex<HashMap<Key, ScrollAt>>> = LazyLock::new(Default::default);

fn restored() -> std::sync::MutexGuard<'static, HashMap<Key, ScrollAt>> {
    RESTORED.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Every scrolled list and box on screen, for the restart handoff.
pub fn export(cx: &App) -> Vec<ScrollHandoff> {
    super::drive::all_views(cx).iter().flat_map(|view| view.read(cx).scroll_handoffs()).collect()
}

/// Positions from the previous build (`hal restart`).
pub fn import(handed_over: Vec<ScrollHandoff>) {
    let mut restored = restored();
    for h in handed_over {
        restored.insert((h.plugin, h.surface, h.reference, h.id), h.at);
    }
}

/// Where list `id` of a view was, if the previous build handed it over: the
/// top row's key and the offset into it.
pub fn take_list(
    plugin: &str,
    surface: &str,
    reference: &str,
    id: &str,
) -> Option<Pending<(String, Pixels)>> {
    match take(plugin, surface, reference, id)? {
        ScrollAt::List { row, offset } => Some(Pending::new((row, px(offset)))),
        ScrollAt::Box { .. } => None,
    }
}

/// Where box `id` of a view was scrolled to, if the previous build handed it over.
pub fn take_box(
    plugin: &str,
    surface: &str,
    reference: &str,
    id: &str,
) -> Option<Pending<Point<Pixels>>> {
    match take(plugin, surface, reference, id)? {
        ScrollAt::Box { x, y } => Some(Pending::new(point(px(x), px(y)))),
        ScrollAt::List { .. } => None,
    }
}

fn take(plugin: &str, surface: &str, reference: &str, id: &str) -> Option<ScrollAt> {
    let mut restored = restored();
    // Nearly always empty (no restart lately): don't build a key.
    if restored.is_empty() {
        return None;
    }
    restored.remove(&(plugin.to_owned(), surface.to_owned(), reference.to_owned(), id.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_position_is_taken_once_and_by_its_kind() {
        let at = |id: &str, at| ScrollHandoff {
            plugin: "hal.conversation".into(),
            surface: "transcript".into(),
            reference: "thread:t1".into(),
            id: id.into(),
            at,
        };
        import(vec![
            at("rows", ScrollAt::List { row: "item-7".into(), offset: 12. }),
            at("box", ScrollAt::Box { x: 0., y: -40. }),
        ]);
        let list = take_list("hal.conversation", "transcript", "thread:t1", "rows").map(|p| p.at);
        assert_eq!(list, Some(("item-7".to_owned(), px(12.))));
        assert!(
            take_list("hal.conversation", "transcript", "thread:t1", "rows").is_none(),
            "taken once"
        );
        assert!(
            take_list("hal.conversation", "transcript", "thread:t1", "box").is_none(),
            "a box isn't a list"
        );
        assert!(
            take_box("hal.conversation", "transcript", "thread:t1", "box").is_none(),
            "gone with the wrong take"
        );
    }
}
