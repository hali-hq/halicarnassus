//! A [`Session`] over its WebSockets: the caller moves bytes and runs
//! timers, and takes [`Action`]s back, oldest first.

use std::collections::VecDeque;

use crate::Secret;
use crate::session::{Effect, Extension, ServerPaths, Session};
use crate::wire::{Incoming, Io, Wire};

/// What the caller must do, in order.
#[derive(Debug, PartialEq)]
pub enum Action {
    /// Open a TCP connection to `host` (a name or an IP, IPv6 without
    /// brackets) on `port`, and report on it as connection `conn`
    /// ([`Client::on_connected`], then [`Client::on_data`] …).
    Connect { conn: u64, host: String, port: u16 },
    /// Write these bytes on connection `conn`, in order, and say how many
    /// went with [`Client::on_written`].
    Write { conn: u64, bytes: Vec<u8> },
    /// Close connection `conn`; its later reports are ignored.
    Close { conn: u64 },
    /// Call [`Client::on_timer`] with `timer` after `delay_ms`, replacing
    /// any earlier timer.
    SetTimer { timer: u64, delay_ms: u64 },
    /// Pairing worked: keep the host's `paths`, `device_id` and `token` (and
    /// show `host_name`).
    Paired { paths: ServerPaths, device_id: String, token: Secret, host_name: String },
    /// A Welcome changed where the paired host can be reached: keep these.
    PathsChanged(ServerPaths),
    /// Something changed: take the changes ([`Session::take_changes`]).
    Wake,
}

/// A session and its connections' WebSockets.
pub struct Client<E = ()> {
    session: Session<E>,
    wire: Wire,
    actions: VecDeque<Action>,
}

impl<E: Extension> Client<E> {
    pub fn new(session: Session<E>) -> Self {
        Client { session, wire: Wire::default(), actions: VecDeque::new() }
    }

    pub fn session(&self) -> &Session<E> {
        &self.session
    }

    /// Change the session; what it asks for becomes actions.
    pub fn run<R>(&mut self, change: impl FnOnce(&mut Session<E>) -> R) -> R {
        let result = change(&mut self.session);
        self.settle();
        result
    }

    /// The next thing to do, oldest first.
    pub fn next_action(&mut self) -> Option<Action> {
        self.actions.pop_front()
    }

    /// The TCP connection `conn` is up.
    pub fn on_connected(&mut self, conn: u64) {
        let result = self.wire.connected(conn);
        self.after_wire(conn, result);
        self.settle();
    }

    /// Bytes came in on `conn`.
    pub fn on_data(&mut self, conn: u64, data: &[u8]) {
        if self.wire.feed(conn, data) {
            self.read(conn);
        }
        self.settle();
    }

    /// `bytes` of what [`Action::Write`] handed over on `conn` were written.
    pub fn on_written(&mut self, conn: u64, bytes: usize) {
        self.wire.written(conn, bytes);
        self.take_io();
    }

    /// Nothing came in on `conn` for a while: ping it, or give up on it if
    /// the last ping went unanswered.
    pub fn on_idle(&mut self, conn: u64) {
        let result = self.wire.idle(conn);
        self.after_wire(conn, result);
        self.settle();
    }

    /// `conn` closed or failed (`error` says why, when it does).
    pub fn on_closed(&mut self, conn: u64, error: Option<String>) {
        self.wire.closed(conn);
        self.session.on_closed(conn, error);
        self.settle();
    }

    pub fn on_timer(&mut self, timer: u64) {
        self.run(|s| s.on_timer(timer));
    }

    /// Carry out the session's effects, and what they lead to.
    fn settle(&mut self) {
        loop {
            let effects = self.session.take_effects();
            if effects.is_empty() {
                return;
            }
            for effect in effects {
                let action = match effect {
                    Effect::Open { conn, url } => {
                        let result = self.wire.open(conn, &url);
                        self.after_wire(conn, result);
                        continue;
                    }
                    Effect::Send { conn, frame } => {
                        let result = self.wire.send(conn, frame);
                        self.after_wire(conn, result);
                        continue;
                    }
                    Effect::Close { conn } => {
                        self.wire.close(conn);
                        self.take_io();
                        continue;
                    }
                    Effect::SetTimer { timer, delay_ms } => Action::SetTimer { timer, delay_ms },
                    Effect::Paired { paths, device_id, token, host_name } => {
                        Action::Paired { paths, device_id, token, host_name }
                    }
                    Effect::PathsChanged(paths) => Action::PathsChanged(paths),
                    Effect::Wake => Action::Wake,
                };
                self.actions.push_back(action);
            }
        }
    }

    fn take_io(&mut self) {
        let io = self.wire.take_io();
        self.actions.extend(io.into_iter().map(|io| match io {
            Io::Connect { conn, host, port } => Action::Connect { conn, host, port },
            Io::Write { conn, bytes } => Action::Write { conn, bytes },
            Io::Close { conn } => Action::Close { conn },
        }));
    }

    fn after_wire(&mut self, conn: u64, result: Result<(), String>) {
        self.take_io();
        if let Err(error) = result {
            self.fail(conn, error);
        }
    }

    fn fail(&mut self, conn: u64, error: String) {
        self.wire.close(conn);
        self.take_io();
        self.session.on_closed(conn, Some(error));
    }

    /// Every message the bytes fed so far make, each handled (and what it
    /// leads to carried out) before the next is read.
    fn read(&mut self, conn: u64) {
        loop {
            let secured = self.session.proven(conn);
            let Some(incoming) = self.wire.next(conn, secured) else {
                return self.take_io();
            };
            self.take_io();
            match incoming {
                Incoming::Opened => self.session.on_open(conn),
                Incoming::Binary(message) => self.session.on_binary(conn, &message),
                Incoming::Text(text) => self.session.on_text(conn, &text),
                Incoming::Closed => {
                    self.wire.close(conn);
                    self.take_io();
                    self.session.on_closed(conn, None);
                }
                Incoming::Failed(error) => self.fail(conn, error),
            }
            // Whatever the session did (a close, say) applies before the
            // next message.
            self.settle();
        }
    }
}
