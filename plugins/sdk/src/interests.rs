//! Saying what your plugin cares about, so it renders and hears only that.
//!
//! Until a plugin calls [`subscribe`], every change to the app's state
//! renders its views again and it hears every host event. Once it has, its
//! views render again only when a [`Topic`] it listed changed (or after it
//! handled something itself: an event, a timer, a `call`, a host event), and
//! it hears only those topics' host events. See `host::subscribe` for the
//! details and each topic for the reads and events it covers.
//!
//! ```ignore
//! use hal_sdk::interests::{self, Interest, Topic};
//!
//! // In `render`: the thread list, and what's said in the thread shown.
//! interests::subscribe(&[
//!     Interest::all(Topic::Threads),
//!     Interest::threads(Topic::ThreadItems, [thread.as_str()]),
//! ]);
//! ```
//!
//! Declare from `render` when what you care about follows what your views
//! show: it's cheap when nothing changed, and a view that now shows another
//! thread declares it as it renders. A debug build of the app logs a render
//! that reads a topic (or a thread) you didn't list.
//!
//! When several views show different threads (a conversation per pane), have
//! each declare for itself too ([`subscribe_view`]): then only the view whose
//! thread changed renders, not all of them.

use std::{cell::RefCell, collections::HashMap};

pub use crate::host::{Interest, Topic};

impl Interest {
    /// Every change to `topic`.
    pub fn all(topic: Topic) -> Self {
        Interest { topic, threads: None, channels: None }
    }

    /// Changes to `topic` about these threads (for [`Topic::Threads`] and
    /// [`Topic::ThreadItems`]), and to the thread list as a whole.
    pub fn threads<I, S>(topic: Topic, ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Interest { topic, threads: Some(ids.into_iter().map(Into::into).collect()), channels: None }
    }

    /// Changes on the channels of these names ([`Topic::Channels`]; see
    /// [`crate::channels`]).
    pub fn channels<I, S>(names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Interest {
            topic: Topic::Channels,
            threads: None,
            channels: Some(names.into_iter().map(Into::into).collect()),
        }
    }
}

impl From<Topic> for Interest {
    fn from(topic: Topic) -> Self {
        Interest::all(topic)
    }
}

thread_local! {
    /// What this instance declared last, as (topic, sorted threads, sorted
    /// channels).
    static DECLARED: RefCell<Option<Vec<Key>>> = const { RefCell::new(None) };
}

type Key = (Topic, Option<Vec<String>>, Option<Vec<String>>);

fn key(interests: &[Interest]) -> Vec<Key> {
    let sorted = |list: &Option<Vec<String>>| {
        let mut list = list.clone();
        if let Some(ids) = &mut list {
            ids.sort();
            ids.dedup();
        }
        list
    };
    let mut key: Vec<Key> =
        interests.iter().map(|i| (i.topic, sorted(&i.threads), sorted(&i.channels))).collect();
    key.sort();
    key
}

/// Say what you care about, replacing what you said before
/// (`host::subscribe`). Skips the call when it's what you said last, so
/// calling it on every render costs next to nothing.
pub fn subscribe(interests: &[Interest]) {
    let key = key(interests);
    let same = DECLARED.with(|d| d.borrow().as_ref() == Some(&key));
    if same {
        return;
    }
    crate::host::subscribe(interests);
    DECLARED.with(|d| *d.borrow_mut() = Some(key));
}

thread_local! {
    /// What each view declared last (`subscribe_view`), by view id.
    static VIEWS: RefCell<HashMap<u64, Vec<Key>>> = RefCell::new(HashMap::new());
}

/// Views remembered at most: closed views' entries are dropped past this,
/// and the views still open just say theirs once more.
const MAX_VIEWS: usize = 256;

/// Say what one of your views cares about (`view` is its `ViewInfo::id`),
/// replacing what you said for it before (`host::subscribe_view`). That view
/// then renders again only for what's listed here (or after you handled
/// something), whatever [`subscribe`] says: list everything its render
/// reads. Skips the call when it's what that view said last, so calling it
/// from the view's `render` costs next to nothing.
///
/// ```ignore
/// // In `render`: this conversation, not every one on screen.
/// interests::subscribe_view(view.id, &[
///     Interest::threads(Topic::Threads, [thread.as_str()]),
///     Interest::threads(Topic::ThreadItems, [thread.as_str()]),
///     Interest::all(Topic::Keybindings),
/// ]);
/// ```
pub fn subscribe_view(view: u64, interests: &[Interest]) {
    let key = key(interests);
    let same = VIEWS.with(|v| v.borrow().get(&view) == Some(&key));
    if same {
        return;
    }
    crate::host::subscribe_view(view, interests);
    VIEWS.with(|v| {
        let mut views = v.borrow_mut();
        if views.len() >= MAX_VIEWS {
            views.clear();
        }
        views.insert(view, key);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_interests_in_another_order_are_the_same() {
        let a = [Interest::threads(Topic::ThreadItems, ["b", "a"]), Interest::all(Topic::Views)];
        let b =
            [Interest::all(Topic::Views), Interest::threads(Topic::ThreadItems, ["a", "b", "a"])];
        assert_eq!(key(&a), key(&b));
        assert_ne!(key(&a), key(&[Interest::all(Topic::Views)]));
        assert_eq!(
            key(&[Interest::channels(["b/v1", "a/v1"])]),
            key(&[Interest::channels(["a/v1", "b/v1", "a/v1"])])
        );
        assert_ne!(key(&[Interest::channels(["a/v1"])]), key(&[Interest::channels(["b/v1"])]));
    }
}
