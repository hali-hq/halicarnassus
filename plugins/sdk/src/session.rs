//! Session state: values the host keeps for your plugin, in memory, until the
//! app quits.
//!
//! Unlike [`Plugin::save_state`](crate::Plugin::save_state), which the host
//! can only call on a healthy plugin, session state also survives a **crash**:
//! after a panic or a runaway loop, **Reload** starts a fresh instance that
//! can read back what the old one wrote. Write as you go (on each edit), read
//! in [`Plugin::init`](crate::Plugin::init).
//!
//! ```ignore
//! fn init(&mut self, previous: Option<String>) {
//!     self.draft = session::get("draft").unwrap_or_default();
//!     self.tabs = session::load("tabs").unwrap_or_default();   // any `Persist` type
//! }
//! fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
//!     if let UiEvent::InputChanged(input) = event && input.id == "draft" {
//!         session::set("draft", &input.text);
//!         self.draft = input.text;
//!     }
//! }
//! ```
//!
//! Which store to use:
//! - **session** (this): working state that should survive reloads and
//!   crashes but not a restart — drafts, scroll positions, open tabs.
//! - **`save_state`**: big or derived state you only want to hand over on a
//!   clean hot reload.
//! - **`host::kv_get`/`kv_set`**: settings and anything that should survive
//!   quitting the app (written to disk).
//!
//! Each plugin gets a few MB; a write over the limit is dropped (and logged by
//! the host), keeping the old value. Session state is cleared when the plugin
//! is disabled or reset.

use crate::{
    host,
    json::{Persist, Value},
};

/// The string stored under `key`.
pub fn get(key: &str) -> Option<String> {
    host::state_get(key)
}

/// Store a string under `key`.
pub fn set(key: &str, value: &str) {
    host::state_set(key, Some(value));
}

/// Delete `key`.
pub fn remove(key: &str) {
    host::state_set(key, None);
}

/// Every key this plugin has stored, sorted.
pub fn keys() -> Vec<String> {
    host::state_keys()
}

/// Delete everything this plugin has stored.
pub fn clear() {
    for key in keys() {
        remove(&key);
    }
}

/// Read a value stored with [`save`]. `None` if it's missing or doesn't parse
/// as `T` (say, after you changed the type).
pub fn load<T: Persist>(key: &str) -> Option<T> {
    decode(&get(key)?)
}

/// Store any [`Persist`] value (see [`persist!`](crate::persist)) as JSON.
pub fn save<T: Persist>(key: &str, value: &T) {
    set(key, &encode(value));
}

fn encode<T: Persist>(value: &T) -> String {
    value.to_json().to_string()
}

fn decode<T: Persist>(text: &str) -> Option<T> {
    T::from_json(&Value::parse(text)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_round_trip() {
        let tabs = vec!["a".to_owned(), "b \"quoted\"".to_owned()];
        assert_eq!(decode::<Vec<String>>(&encode(&tabs)), Some(tabs));
        assert_eq!(decode::<Option<u32>>(&encode(&Some(7u32))), Some(Some(7)));
        assert_eq!(decode::<Vec<String>>("not json"), None);
        assert_eq!(decode::<bool>("\"wrong type\""), None);
    }
}
