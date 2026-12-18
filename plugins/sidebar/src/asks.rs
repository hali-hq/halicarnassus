//! Threads whose agent ended its turn on a question to the user ("Should I
//! merge it?"), with no prompt open: "Now" lists them under "Asked you" until
//! the user answers (a turn they write in) or dismisses that question. The host says
//! which threads asked (`thread-asked`), for this computer's threads and the
//! paired computers'; dismissals stay on this device.

use std::collections::HashMap;

use hal_sdk::*;

/// What marks an asked thread: not amber (needs you), green (finished),
/// blue (working), nor the accent, which is sand.
pub(super) const COLOR: &str = "series-6";

/// The questions the user dismissed, by thread (its qualified id): the
/// question's item id. Saved by [`Self::saved`].
#[derive(Default)]
pub(super) struct Asks {
    dismissed: HashMap<String, u64>,
}

impl Asks {
    /// Reads what [`Self::saved`] saved: a line per thread, its id, a space
    /// and the item id (split at the last space, so an id may hold spaces).
    pub fn load(saved: Option<&str>) -> Self {
        let dismissed = saved
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let (id, item) = l.rsplit_once(' ')?;
                Some((id.to_owned(), item.parse().ok()?))
            })
            .collect();
        Self { dismissed }
    }

    /// Share the same dismissals with the host's thread status.
    pub fn publish(&self) {
        let questions: Vec<_> =
            self.dismissed.iter().map(|(id, item)| (id.clone(), *item)).collect();
        host::set_dismissed_questions(&questions);
    }

    /// The dismissals to save, dropping those of threads that are `gone`
    /// (removed or forgotten, never only offline).
    pub fn saved(&mut self, gone: &dyn Fn(&str) -> bool) -> Option<String> {
        self.dismissed.retain(|id, _| !gone(id) && !id.is_empty() && !id.contains('\n'));
        let mut lines: Vec<String> =
            self.dismissed.iter().map(|(id, item)| format!("{id} {item}")).collect();
        lines.sort();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    /// `thread` asked `question` (the host's answer), and the user hasn't
    /// dismissed it.
    pub fn asked(&self, thread: &str, question: Option<u64>) -> bool {
        question.is_some_and(|q| self.dismissed.get(thread) != Some(&q))
    }

    /// What its menu offers: Some(true) "Dismiss question", Some(false)
    /// "Mark as asked", none for a thread that didn't ask.
    pub fn menu(&self, thread: &str, question: Option<u64>) -> Option<bool> {
        question.map(|_| self.asked(thread, question))
    }

    /// Dismisses `question`, or marks it asked again. True if it changed.
    pub fn set_dismissed(&mut self, thread: &str, question: Option<u64>, dismissed: bool) -> bool {
        let Some(q) = question else { return false };
        if dismissed {
            self.dismissed.insert(thread.to_owned(), q) != Some(q)
        } else {
            self.dismissed.remove(thread).is_some()
        }
    }
}

/// An asked thread's mark: a speech bubble.
pub(super) fn asked_mark() -> El {
    thread_asked_mark()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_stays_until_dismissed_and_comes_back() {
        let mut asks = Asks::default();
        assert!(asks.asked("t", Some(7)));
        assert!(!asks.asked("t", None));
        assert_eq!(asks.menu("t", None), None);
        assert!(asks.set_dismissed("t", Some(7), true));
        assert!(!asks.asked("t", Some(7)));
        assert_eq!(asks.menu("t", Some(7)), Some(false));
        assert!(asks.set_dismissed("t", Some(7), false));
        assert!(asks.asked("t", Some(7)));
        assert_eq!(asks.menu("t", Some(7)), Some(true));
        // Dismissed, then a later question (another item): it shows again.
        asks.set_dismissed("t", Some(7), true);
        assert!(asks.asked("t", Some(9)));
        // Nothing asked: nothing to dismiss.
        assert!(!asks.set_dismissed("u", None, true));
    }

    #[test]
    fn a_remote_dismissal_outlives_its_computer_going_offline() {
        let id = "remote:mac 2:abc";
        let mut asks = Asks::default();
        asks.set_dismissed(id, Some(4), true);
        // Offline: the host says nothing asked; kept, not gone.
        assert!(!asks.asked(id, None));
        let saved = asks.saved(&|_| false);
        let mut back = Asks::load(saved.as_deref());
        // Back with the same question: still dismissed; a new one shows.
        assert!(!back.asked(id, Some(4)));
        assert!(back.asked(id, Some(5)));
        // Removed for good: dropped.
        assert_eq!(back.saved(&|gone| gone == id), None);
    }

    #[test]
    fn saved_dismissals_read_back_and_skip_broken_lines() {
        let asks = Asks::load(Some("a 4\nid with spaces 5\nbroken\nb x"));
        assert!(!asks.asked("a", Some(4)));
        assert!(!asks.asked("id with spaces", Some(5)));
        assert!(asks.asked("b", Some(1)));
    }
}
