//! What the user's closes let go of, said to the host: a tab, a pane or a
//! workspace closed by the user (⌘W, ⇧⌘W, a ✕, a middle click, ⌘⇧Z)
//! publishes the terminals it removed on the reserved channel [`CHANNEL`],
//! once per event (stage 2 of `docs/design/desktop-remote-terminals.md`,
//! "The close signal").
//!
//! The host reads that only from an invocation it authorized for the
//! user's own input, and never keeps it as channel state. Navigation,
//! evicting history, clearing Forward and `close` requests (another
//! plugin's, ctrl-`) publish nothing, so what they let go of parks.

use std::cell::RefCell;

use hal_sdk::{channels, json::Value};

/// The reserved channel, and its one key.
pub const CHANNEL: &str = "hal.layout-close/v1";
pub const KEY: &str = "closed";

thread_local! {
    /// What this event's closes removed, until it's published.
    static CLOSED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Whether `reference` names a terminal, this device's or a paired
/// computer's: only those are said.
fn is_terminal(reference: &str) -> bool {
    reference.starts_with("terminal:")
        || hal_sdk::remote::computer_reference(reference)
            .is_some_and(|(_, inner)| inner.starts_with("terminal:"))
}

/// A user's close removed `references`.
pub fn note(references: impl IntoIterator<Item = String>) {
    CLOSED.with_borrow_mut(|closed| {
        for reference in references {
            if is_terminal(&reference) && !closed.contains(&reference) {
                closed.push(reference);
            }
        }
    });
}

/// Say what this event's closes removed, if anything.
pub fn publish() {
    let closed = CLOSED.take();
    if closed.is_empty() {
        return;
    }
    let json = Value::Array(closed.into_iter().map(Value::String).collect()).to_string();
    // Never refused: outside an authorized close the host drops it, and
    // logs that.
    channels::publish(CHANNEL, KEY, &json).ok();
}

/// For tests: what's waiting to be said, taken.
#[cfg(test)]
pub fn take() -> Vec<String> {
    CLOSED.take()
}
