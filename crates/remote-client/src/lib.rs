//! The client side of Halicarnassus's remote API (`hal-remote-proto`), sans
//! IO: what the phone apps' core (`mobile/core`) and the desktop's remote
//! client share.
//!
//! The caller opens plain TCP connections and runs timers, and reports what
//! happens ([`Client::on_connected`], [`Client::on_data`], …); this speaks
//! WebSocket over those bytes itself, with hard limits (`wire.rs`), runs the
//! handshake and pairing, keeps the state (projects, threads, open
//! transcripts), decides reconnects, and says what to do next as
//! [`Action`]s. When something changes it asks for [`Action::Wake`], and the
//! caller takes everything changed since with [`Session::take_changes`]
//! when it's ready.
//!
//! What it keeps is the protocol's own: [`hal_remote_proto::Item`]s by their stable
//! `u64` ids, changed in place by [`RawPatch`]es. Making views of them
//! (markdown, rows) is the caller's.
//!
//! What a client does beyond the base protocol (plugin views) plugs in as
//! an [`Extension`]; both clients keep their views in a [`Mounts`]. Which
//! protocol features it asks for ([`Options::features`]) decides what the
//! host sends it: a client that asks for none (the phone) gets what phones
//! always got.
//!
//! The user-facing texts speak of "the Mac" and "this phone", as the phone
//! app shows them; a desktop client rewords them with [`for_computer`].
//! What a host can make a client hold is capped ([`limits`]).

mod client;
mod detail;
pub mod limits;
pub mod mounts;
mod session;
pub mod terminals;
mod transcript;
mod wire;
mod words;

pub use client::{Action, Client};
pub use detail::{DetailKey, DetailState, DetailUpdate, MAX_HELD_BYTES as MAX_DETAIL_BYTES_HELD};
pub use mounts::{MountSpec, Mounts, Policy};
pub use session::{
    Changes, Clock, Connection, Credentials, EARLIER_ITEMS, Effect, ExtOut, Extension,
    HANDSHAKE_TIMEOUT_MS, HOLD_MS, HeldOp, MAX_HELD, OPEN_ITEMS, Options, PAIRING_CANCELLED,
    PAIRING_INTERRUPTED, PAIRING_MAX_MESSAGE, PAIRING_TIMED_OUT, PAIRING_TIMEOUT_MS, Responder,
    ServerPaths, Session,
};
pub use transcript::{MAX_HELD_ITEMS, RawPatch};
pub use wire::WRITE_WINDOW;
pub use words::for_computer;

/// A secret (a pairing code, a device's token). Its `Debug` doesn't show it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(text: String) -> Self {
        Secret(text)
    }

    pub fn reveal(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// Why a request failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("Not connected")]
    NotConnected,
    #[error("The connection was lost")]
    Disconnected,
    /// The host's own reason.
    #[error("{reason}")]
    Host { reason: String },
    #[error("The host sent something this client doesn't understand")]
    Unexpected,
    /// [`Session::cancel_held`] took it back.
    #[error("Cancelled")]
    Cancelled,
    /// It went out already, so it can't be taken back.
    #[error("Already sent")]
    AlreadySent,
    /// It waited for a connection past [`HOLD_MS`] and never went.
    #[error("Not sent: the host was unreachable for too long")]
    Expired,
    #[error("Too many messages are waiting to send")]
    TooManyWaiting,
    /// It went, the reply was lost, and it waited past [`HOLD_MS`] to go
    /// again: it may or may not have happened.
    #[error("Couldn't confirm it was sent: check the thread before sending it again")]
    Unconfirmed,
    /// A new thread's project isn't in the host's project list on this
    /// connection: nothing went out ([`Session::offers_project`]).
    #[error("That project isn't on that computer any more: nothing was sent")]
    ProjectGone,
    /// Refused on this side, before it went out: the host didn't grant
    /// what the request needs (an older build). Not the host's answer, so
    /// a request that may have reached it before isn't settled by it.
    #[error("{reason}")]
    NotGranted { reason: String },
}

#[cfg(test)]
mod tests;
