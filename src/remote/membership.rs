//! Whether this computer's trusted layout has a terminal, anywhere in its
//! workspaces' panes, tabs or Back/Forward (`docs/design/desktop-remote-terminals.md`,
//! "Membership: asking the trusted layout").
//!
//! The answer comes from the layout's host-only `has-terminals`, called
//! through `registry::query_layout`'s quiet path: anything amiss is
//! `unsure`, so the close it was for parks the shell.

use gpui::App;

pub use crate::plugins::layout_close::Membership;

/// The word the terminal plugin takes (`computer-close`, `local-closed`).
pub fn word(membership: Membership) -> &'static str {
    match membership {
        Membership::Yes => "yes",
        Membership::No => "no",
        Membership::Unsure => "unsure",
    }
}

/// The layout's answer for each `(server, process)` identity, in order:
/// `server` is empty for this computer's own `terminal:<process>`.
/// At most one call per host event: the caller batches.
pub fn query(ids: &[(&str, &str)], cx: &mut App) -> Vec<Membership> {
    crate::plugins::layout_close::asked(cx);
    #[cfg(test)]
    if let Some(answer) = tests::BY_STATE.with_borrow(|f| f.as_ref().map(|f| f())) {
        tests::ASKED.with_borrow_mut(|asked| {
            asked.extend(ids.iter().map(|(s, p)| ((*s).to_owned(), (*p).to_owned())));
        });
        return ids.iter().map(|_| answer).collect();
    }
    #[cfg(test)]
    if let Some(answer) = tests::ANSWER.with_borrow(Clone::clone) {
        tests::ASKED.with_borrow_mut(|asked| {
            asked.extend(ids.iter().map(|(s, p)| ((*s).to_owned(), (*p).to_owned())));
        });
        return ids.iter().map(|_| answer).collect();
    }
    let asked: Vec<(String, String)> =
        ids.iter().map(|(s, p)| ((*s).to_owned(), (*p).to_owned())).collect();
    crate::plugins::registry::query_layout(&asked, cx)
}

/// The trusted layout's instance serial now (`None`: no trusted layout).
pub fn layout_serial(cx: &App) -> Option<u64> {
    #[cfg(test)]
    if tests::ANSWER.with_borrow(Option::is_some) {
        return tests::SERIAL.get();
    }
    crate::plugins::layout_close::trusted_layout(cx)
}

#[cfg(test)]
pub mod tests {
    use std::cell::{Cell, RefCell};

    use super::Membership;

    thread_local! {
        /// What [`super::layout_serial`] answers while [`ANSWER`] is set.
        pub static SERIAL: Cell<Option<u64>> = const { Cell::new(Some(1)) };
        /// What [`super::query`] answers in a test, for every identity.
        pub static ANSWER: RefCell<Option<Membership>> = const { RefCell::new(None) };
        /// What it answers for every identity, worked out from the
        /// layout's state when asked; before [`ANSWER`].
        pub static BY_STATE: RefCell<Option<Box<dyn Fn() -> Membership>>> =
            const { RefCell::new(None) };
        /// What it was asked.
        pub static ASKED: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    }

    /// Answer `answer` from now on in this test's thread.
    pub fn answer(answer: Option<Membership>) {
        ANSWER.with_borrow_mut(|a| *a = answer);
        ASKED.with_borrow_mut(Vec::clear);
        SERIAL.set(Some(1));
    }
}
