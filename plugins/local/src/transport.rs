//! How requests reach the model server: a small interface, so the agent
//! loop runs the same over the host's HTTP ([`Http`]) and over recorded
//! responses in tests ([`Replay`]).

use std::collections::BTreeMap;
#[cfg(test)]
use std::collections::VecDeque;

use hal_sdk::{
    http::{self, Response},
    json::Value,
};

/// What's new on a request since the last [`Transport::poll`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Poll {
    /// The response's status, once its head has arrived.
    pub status: Option<u16>,
    /// Body bytes that arrived since the last poll.
    pub body: Vec<u8>,
    /// It has ended (see `error`).
    pub done: bool,
    /// Why it failed to complete: refused, unreachable, timed out, cancelled.
    /// A 4xx/5xx isn't one: read `status` and the body.
    pub error: Option<String>,
}

/// Sends requests and reports what comes back. `tag` is what the plugin
/// gets as `UiEvent::Action` whenever there's news for [`Transport::poll`].
pub trait Transport {
    /// Start a request: `body` is POSTed as JSON, or it's a GET without one.
    fn start(&mut self, url: &str, body: Option<&Value>, tag: &str) -> Result<u32, String>;
    /// What's new; `None` if the request is gone (forgotten, or the app
    /// restarted since).
    fn poll(&mut self, handle: u32) -> Option<Poll>;
    /// Drop it, cancelling it if it's still running.
    fn forget(&mut self, handle: u32);
}

/// The host's HTTP (`hal_sdk::http`, the "local-network" capability).
#[derive(Default)]
pub struct Http {
    running: BTreeMap<u32, Response>,
}

impl Transport for Http {
    fn start(&mut self, url: &str, body: Option<&Value>, tag: &str) -> Result<u32, String> {
        let request = match body {
            Some(body) => http::post(url).json(body),
            // Listing models: an answer comes at once or not at all.
            None => http::get(url).timeout_ms(5_000),
        };
        let response = request.send(tag)?;
        let handle = response.handle;
        self.running.insert(handle, response);
        Ok(handle)
    }

    fn poll(&mut self, handle: u32) -> Option<Poll> {
        // A request from before a hot reload: read it from the start.
        let response =
            self.running.entry(handle).or_insert_with(|| Response::from_handle(handle, 0));
        let info = response.state()?;
        Some(Poll {
            status: info.status,
            body: response.read(),
            done: info.done,
            error: info.error,
        })
    }

    fn forget(&mut self, handle: u32) {
        match self.running.remove(&handle) {
            Some(response) => response.forget(),
            None => Response::from_handle(handle, 0).forget(),
        }
    }
}

/// One recorded response.
#[cfg(test)]
#[derive(Clone, Debug, Default)]
pub struct Recording {
    pub status: u16,
    pub body: String,
    /// A transport failure instead (no status).
    pub error: Option<String>,
}

#[cfg(test)]
impl Recording {
    pub fn ok(body: &str) -> Self {
        Recording { status: 200, body: body.to_owned(), error: None }
    }
}

/// Replays recorded responses in order, whatever is asked, and keeps what
/// was sent (for tests).
#[cfg(test)]
#[derive(Default)]
pub struct Replay {
    pub queue: VecDeque<Recording>,
    /// (url, body) of every request started.
    pub sent: Vec<(String, Option<Value>)>,
    live: BTreeMap<u32, Recording>,
    next: u32,
}

#[cfg(test)]
impl Replay {
    pub fn new(recordings: impl IntoIterator<Item = Recording>) -> Self {
        Replay { queue: recordings.into_iter().collect(), ..Replay::default() }
    }
}

#[cfg(test)]
impl Transport for Replay {
    fn start(&mut self, url: &str, body: Option<&Value>, _tag: &str) -> Result<u32, String> {
        self.sent.push((url.to_owned(), body.cloned()));
        let recording = self.queue.pop_front().ok_or("Nothing more was recorded.")?;
        self.next += 1;
        self.live.insert(self.next, recording);
        Ok(self.next)
    }

    fn poll(&mut self, handle: u32) -> Option<Poll> {
        let recording = self.live.get_mut(&handle)?;
        let body = std::mem::take(&mut recording.body).into_bytes();
        let status = recording.error.is_none().then_some(recording.status);
        Some(Poll { status, body, done: true, error: recording.error.clone() })
    }

    fn forget(&mut self, handle: u32) {
        self.live.remove(&handle);
    }
}
