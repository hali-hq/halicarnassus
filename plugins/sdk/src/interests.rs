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

use std::cell::RefCell;

pub use crate::host::{Interest, Topic};

impl Interest {
    /// Every change to `topic`.
    pub fn all(topic: Topic) -> Self {
        Interest { topic, threads: None }
    }

    /// Changes to `topic` about these threads (for [`Topic::Threads`] and
    /// [`Topic::ThreadItems`]), and to the thread list as a whole.
    pub fn threads<I, S>(topic: Topic, ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Interest { topic, threads: Some(ids.into_iter().map(Into::into).collect()) }
    }
}

impl From<Topic> for Interest {
    fn from(topic: Topic) -> Self {
        Interest::all(topic)
    }
}

thread_local! {
    /// What this instance declared last, as (topic, sorted threads).
    static DECLARED: RefCell<Option<Vec<Key>>> = const { RefCell::new(None) };
}

type Key = (Topic, Option<Vec<String>>);

fn key(interests: &[Interest]) -> Vec<Key> {
    let mut key: Vec<Key> = interests
        .iter()
        .map(|i| {
            let mut threads = i.threads.clone();
            if let Some(ids) = &mut threads {
                ids.sort();
                ids.dedup();
            }
            (i.topic, threads)
        })
        .collect();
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
    }
}
