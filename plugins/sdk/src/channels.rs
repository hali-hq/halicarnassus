//! Channels: values a plugin publishes for any other plugin to read.
//!
//! A publisher keeps the latest value per key on a named channel
//! ([`publish`]); readers list what's there ([`published`]) and hear when it
//! changes (`HostEvent::ChannelChanged`). Neither knows the other: they share
//! only the channel's name, and any number of plugins can publish or read.
//! The host stores values and scopes them; it knows nothing of what they
//! mean.
//!
//! ```ignore
//! use hal_sdk::{channels, interests::{self, Interest}};
//!
//! const ALLOWANCE: &str = "hal.allowance/v1";
//!
//! // A publisher, in `init` and whenever its reading changes:
//! channels::publish(ALLOWANCE, "claude", &reading_json)?;
//!
//! // A reader, in `render`: say it reads the channel, then read it.
//! interests::subscribe(&[Interest::channels([ALLOWANCE])]);
//! for value in channels::published(ALLOWANCE, info.project.as_deref()) {
//!     // value.plugin, value.key, value.value (JSON)
//! }
//! ```
//!
//! - **Names:** after the owner, with a version (`hal.allowance/v1`). A
//!   change that breaks readers takes a new name, so old readers just see
//!   nothing.
//! - **Lifetime:** in memory only. Your values go when you withdraw them,
//!   or your plugin reloads, crashes or is removed, and nobody reads them
//!   while it's disabled: publish in `init`, and again when they change.
//!   Republishing the same value tells nobody, so publishing on every
//!   change of your own state is fine. `render` can't publish: it's refused.
//! - **Scope:** readers pass the folder they show to [`published`], and a
//!   project plugin's values come back only for a folder in its project
//!   (the reader's word for it, as with `mentionables(cwd)`); an app-wide
//!   plugin's come back everywhere, the phone included.
//! - **Order:** [`published`] sorts by plugin id, then key: draw them in
//!   that order rather than sorting them yourself.
//!
//! # A change event is for rereading only
//!
//! `ChannelChanged(name)` means "read `name` again", nothing more. Don't
//! publish, refresh a source or start work in answer to it: a plugin that
//! republishes on a channel it hears about (with a fresh timestamp, say),
//! or two that answer each other's changes, go round in circles a frame at
//! a time. The host stops telling anyone of a channel whose changes have
//! answered its changes 8 rounds deep, and logs "[channels] <name> keeps
//! changing in answer to itself": readers then go stale, and that line is
//! a bug in the plugins named. Reading one channel and publishing on
//! another from it (an aggregator) is fine. Refresh on your own schedule
//! or on the user's request, and publish what that finds.

pub use crate::host::ChannelValue;

/// Host channel (no values) announcing that `host::archived_threads`
/// changed: a thread was archived, restored or deleted for good, here or on
/// a paired computer, or a paired computer's list came or went.
pub const ARCHIVE_CHANNEL: &str = "hal.threads/archive";

/// Publish `json` on `channel` as yours, for `key`, replacing what you
/// published for that key before (`host::publish`). Takes effect when your
/// call returns. `Err` says why it was refused (a name, key or value too
/// long, a value that isn't JSON, too much in all); nothing changes then.
pub fn publish(channel: &str, key: &str, json: &str) -> Result<(), String> {
    if json.is_empty() {
        return Err("An empty value withdraws it: call `channels::withdraw`.".to_owned());
    }
    crate::host::publish(channel, key, json)
}

/// Withdraw what you published on `channel` for `key`, if anything.
/// `Err` only for a channel or key that couldn't have been published.
pub fn withdraw(channel: &str, key: &str) -> Result<(), String> {
    crate::host::publish(channel, key, "")
}

/// What plugins published on `channel`, by plugin id, then key
/// (`host::published`). `project` is the folder you show it for (a
/// thread's), so that project plugins' values there show too; `None`: only
/// app-wide plugins'. List the channel in an interest
/// ([`Interest::channels`](crate::interests::Interest::channels)) so your
/// views render again when it changes.
pub fn published(channel: &str, project: Option<&str>) -> Vec<ChannelValue> {
    crate::host::published(channel, project)
}
