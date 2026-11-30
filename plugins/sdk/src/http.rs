//! HTTP(S) to servers on this Mac and the local network: Ollama, LM Studio,
//! llama.cpp, a dev server on `localhost`.
//!
//! Needs the `"local-network"` capability: add `.capability("local-network")`
//! to your manifest. The user is asked once whether your plugin may reach
//! local servers (built-ins and your copies of them aren't asked). Only local
//! hosts can be reached for now: loopback, private and link-local addresses,
//! `localhost`, and names whose lookup stays on the local network (a single
//! label like `nas`, `*.local`, `*.lan`, `*.home.arpa`, `*.internal`) that
//! resolve to such an address. Any other name is refused without being
//! looked up, so an intranet name like `ollama.corp.example.com` doesn't
//! work: use its address. Refusals are the request's error.
//!
//! Requests run in the host, off the main thread, and belong to your plugin
//! id: they carry on across hot reloads and crashes. Whenever something
//! arrives (the response's head, more of its body, its end, an error) you get
//! `UiEvent::Action(on_change)` with no view, at most about once a frame per
//! request. Read what's new then.
//!
//! Streaming a chat completion from an OpenAI-compatible server:
//!
//! ```ignore
//! use hal_sdk::{*, http::{self, Response, Sse}, json::Value};
//!
//! // Start it (the body is a `json::Value` you built):
//! self.chat = Some(http::post("http://localhost:11434/v1/chat/completions")
//!     .json(&body)
//!     .send("chat")?);
//! self.sse = Sse::default();
//!
//! // In handle, on UiEvent::Action("chat"):
//! let Some(chat) = &mut self.chat else { return };
//! let Some(info) = chat.state() else { return };     // gone (app restarted)
//! if info.status.is_some_and(|s| s >= 400) {
//!     self.error_body.push_str(&chat.read_string()); // the server's explanation
//! } else {
//!     for event in self.sse.feed(&chat.read()) {
//!         if event.is_done() { break }
//!         let delta = Value::parse(&event.data);    // {"choices":[{"delta":…}]}
//!         // …
//!     }
//! }
//! if info.done {
//!     if let Some(err) = info.error { /* refused, connection refused, timeout… */ }
//!     else if let Some(s) = info.status.filter(|s| *s >= 400) {
//!         let why = http::status_error(s, &self.error_body);
//!     }
//!     chat.forget();
//! }
//! ```
//!
//! For NDJSON (Ollama's own `/api/chat`), use [`Lines`] instead of [`Sse`].

use crate::{
    host::{self, HttpInfo, HttpSpec},
    json::Value,
};

/// A request to build and [`send`](Request::send). Start with [`get`],
/// [`post`] or [`request`].
#[derive(Clone, Debug)]
pub struct Request(HttpSpec);

/// A GET request for `url`.
pub fn get(url: &str) -> Request {
    request("GET", url)
}

/// A POST request for `url`.
pub fn post(url: &str) -> Request {
    request("POST", url)
}

/// A request with any method ("PUT", "DELETE", …) for `url`.
pub fn request(method: &str, url: &str) -> Request {
    Request(HttpSpec { method: method.to_ascii_uppercase(), url: url.into(), ..Default::default() })
}

impl Request {
    /// Add a request header.
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.0.headers.push((name.into(), value.into()));
        self
    }

    /// `Authorization: Bearer <token>`, for servers that want an API key.
    pub fn bearer(self, token: &str) -> Self {
        self.header("authorization", &format!("Bearer {token}"))
    }

    /// The request body, as bytes or text. Set a `content-type` with
    /// [`Request::header`].
    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.0.body = body.into();
        self
    }

    /// A JSON body, with `content-type: application/json`.
    pub fn json(self, value: &Value) -> Self {
        self.header("content-type", "application/json").body(value.to_string())
    }

    /// Give up after `ms` milliseconds in all (connecting and reading the
    /// whole body). Without one a stream runs as long as the server keeps it
    /// open; connecting still gives up after 10 s.
    pub fn timeout_ms(mut self, ms: u32) -> Self {
        self.0.timeout_ms = Some(ms);
        self
    }

    /// What will be sent, as the host gets it.
    pub fn spec(&self) -> &HttpSpec {
        &self.0
    }

    /// Start it. You get `UiEvent::Action(on_change)` (with no view)
    /// whenever something arrives. Fails without starting if the URL isn't
    /// an `http(s)://` one, the capability isn't granted, or you have 8
    /// requests running already. A host that isn't local fails once it's
    /// running, as the request's [`HttpInfo::error`].
    pub fn send(&self, on_change: &str) -> Result<Response, String> {
        let handle = host::http_request(&self.0, on_change)?;
        Ok(Response::from_handle(handle, 0))
    }
}

/// A request you started, and how far you've read its body. Keep it in your
/// plugin state; across a hot reload, keep [`Response::handle`] and where to
/// carry on (`offset - pending()`, see [`Response::pending`]) and carry on
/// with [`Response::from_handle`].
#[derive(Clone, Debug, Default)]
pub struct Response {
    /// The host's handle for it.
    pub handle: u32,
    /// The next body byte to read (absolute).
    pub offset: u64,
    /// Body bytes the host dropped before they were read (it keeps the last
    /// 4 MB of each body).
    pub missed: u64,
    /// An incomplete UTF-8 sequence carried over by [`Response::read_string`].
    partial: Vec<u8>,
}

/// The most to pull per host call.
const CHUNK: u32 = 1 << 20;

impl Response {
    /// Request `handle`, read from body offset `offset` on.
    pub fn from_handle(handle: u32, offset: u64) -> Self {
        Response { handle, offset, ..Default::default() }
    }

    /// Where it stands; `None` if it's gone (forgotten, or the app restarted
    /// since).
    pub fn state(&self) -> Option<HttpInfo> {
        host::http_state(self.handle)
    }

    /// Every body byte that arrived since the last read.
    pub fn read(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some(chunk) = host::http_read(self.handle, self.offset, CHUNK) {
            self.missed += chunk.start.saturating_sub(self.offset);
            self.offset = chunk.end;
            if chunk.data.is_empty() {
                break;
            }
            out.extend_from_slice(&chunk.data);
        }
        out
    }

    /// New body bytes as text. A multi-byte character split across reads is
    /// held back until the rest arrives; invalid bytes become U+FFFD.
    pub fn read_string(&mut self) -> String {
        let new = self.read();
        text(&mut self.partial, &new)
    }

    /// Bytes [`Response::read_string`] has read but held back (the start of
    /// a character not complete yet). To carry on after a reload, keep
    /// `offset - pending()`, not `offset`, or they're lost.
    pub fn pending(&self) -> usize {
        self.partial.len()
    }

    /// Stop it if it's running: it ends with the error "Cancelled".
    pub fn cancel(&self) {
        host::http_cancel(self.handle)
    }

    /// Drop it and its body in the host (cancelling it if it's running).
    pub fn forget(&self) {
        host::http_forget(self.handle)
    }
}

/// `held` and `new` as text, holding back an incomplete character at the
/// end in `held`.
fn text(held: &mut Vec<u8>, new: &[u8]) -> String {
    let mut bytes = std::mem::take(held);
    bytes.extend_from_slice(new);
    let keep = crate::process::incomplete_tail(&bytes);
    *held = bytes.split_off(bytes.len() - keep);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A line-delimited stream (NDJSON: one JSON value per line) split into
/// lines across reads. Feed it what [`Response::read`] returns.
#[derive(Clone, Debug, Default)]
pub struct Lines {
    /// The unfinished line so far.
    partial: Vec<u8>,
}

/// Most bytes of an unfinished line kept; past this it's dropped.
const MAX_LINE: usize = 16 << 20;

impl Lines {
    /// The lines finished in `bytes` (and before), without their `\n` or
    /// `\r\n`, empty ones included. Invalid UTF-8 becomes U+FFFD.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<String> {
        // Only the new bytes can hold a newline: what's held back has none.
        let Some(end) = bytes.iter().rposition(|&b| b == b'\n') else {
            self.partial.extend_from_slice(bytes);
            if self.partial.len() > MAX_LINE {
                self.partial.clear();
            }
            return Vec::new();
        };
        let mut done = std::mem::replace(&mut self.partial, bytes[end + 1..].to_vec());
        done.extend_from_slice(&bytes[..end]);
        done.split(|&b| b == b'\n')
            .map(|line| {
                String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line)).into_owned()
            })
            .collect()
    }

    /// At the end of the stream: the last line, if it had no newline.
    pub fn finish(&mut self) -> Option<String> {
        let line = std::mem::take(&mut self.partial);
        (!line.is_empty()).then(|| String::from_utf8_lossy(&line).into_owned())
    }

    /// Bytes held back as the unfinished line: `response.offset - pending()`
    /// is where it starts, to carry on from after a reload.
    pub fn pending(&self) -> usize {
        self.partial.len()
    }
}

/// One server-sent event.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SseEvent {
    /// Its `event:` name; empty for an unnamed one (a "message").
    pub event: String,
    /// Its `data:` lines, joined with `\n`.
    pub data: String,
}

impl SseEvent {
    /// OpenAI-compatible servers' end of stream: `data: [DONE]`.
    pub fn is_done(&self) -> bool {
        self.data == "[DONE]"
    }
}

/// A server-sent event stream (`text/event-stream`, what OpenAI-compatible
/// servers stream completions as) split into events across reads. Feed it
/// what [`Response::read`] returns. Comments, `id:` and `retry:` are
/// skipped.
#[derive(Clone, Debug, Default)]
pub struct Sse {
    lines: Lines,
    event: String,
    data: String,
    has_data: bool,
}

impl Sse {
    /// The events finished in `bytes` (and before).
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<SseEvent> {
        let mut events = Vec::new();
        for line in self.lines.feed(bytes) {
            if line.is_empty() {
                if self.has_data {
                    events.push(SseEvent {
                        event: std::mem::take(&mut self.event),
                        data: std::mem::take(&mut self.data),
                    });
                }
                self.event.clear();
                self.has_data = false;
                continue;
            }
            let (field, value) = match line.split_once(':') {
                Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
                None => (line.as_str(), ""),
            };
            match field {
                "data" => {
                    if self.has_data {
                        self.data.push('\n');
                    }
                    self.data.push_str(value);
                    self.has_data = true;
                }
                "event" => value.clone_into(&mut self.event),
                // Comments (an empty field), `id`, `retry`.
                _ => {}
            }
        }
        events
    }
}

/// Words for a request that ended with error status `status`, from its
/// body: the `error.message` (or `error`, or `message`) of a JSON body, as
/// OpenAI-compatible servers send, else the start of the body's text.
/// E.g. "HTTP 404: model 'qwen3.5:9b' not found".
pub fn status_error(status: u16, body: &str) -> String {
    let parsed = Value::parse(body.trim());
    let message = parsed.as_ref().and_then(|v| {
        let error = v.get("error");
        error
            .and_then(|e| e.get("message"))
            .or(error)
            .or_else(|| v.get("message"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    let detail = message.unwrap_or_else(|| {
        let text = body.trim();
        match text.char_indices().nth(200) {
            Some((cut, _)) => format!("{}…", &text[..cut]),
            None => text.to_owned(),
        }
    });
    if detail.is_empty() { format!("HTTP {status}") } else { format!("HTTP {status}: {detail}") }
}

/// A GET with nothing set: `HttpSpec { url: …, ..Default::default() }`.
impl Default for HttpSpec {
    fn default() -> Self {
        HttpSpec {
            method: String::new(),
            url: String::new(),
            headers: Vec::new(),
            body: Vec::new(),
            timeout_ms: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_split_across_reads() {
        let mut lines = Lines::default();
        assert!(lines.feed(b"{\"a\":").is_empty());
        assert_eq!(lines.feed(b"1}\r\n{\"b\":2}\n\n{\"c\""), ["{\"a\":1}", "{\"b\":2}", ""]);
        assert_eq!(lines.pending(), 4);
        assert_eq!(lines.finish().as_deref(), Some("{\"c\""));
        assert_eq!(lines.finish(), None);
    }

    #[test]
    fn sse_events_across_reads() {
        let mut sse = Sse::default();
        let stream = b": keep-alive\n\ndata: {\"x\":1}\n\nevent: note\ndata:a\ndata: b\nid: 7\n\ndata: [DONE]\n\n";
        let (a, b) = stream.split_at(17);
        let mut events = sse.feed(a);
        events.extend(sse.feed(b));
        assert_eq!(
            events,
            [
                SseEvent { event: String::new(), data: "{\"x\":1}".into() },
                SseEvent { event: "note".into(), data: "a\nb".into() },
                SseEvent { event: String::new(), data: "[DONE]".into() },
            ]
        );
        assert!(events[2].is_done());
    }

    #[test]
    fn lines_split_mid_crlf_and_mid_character() {
        let mut lines = Lines::default();
        assert!(lines.feed(b"a\r").is_empty());
        assert_eq!(lines.feed(b"\nb\r\n"), ["a", "b"]);
        let word = "caf\u{e9}\n".as_bytes();
        assert!(lines.feed(&word[..4]).is_empty());
        assert_eq!(lines.feed(&word[4..]), ["caf\u{e9}"]);
        assert_eq!(lines.pending(), 0);
    }

    #[test]
    fn sse_comment_between_data_lines() {
        let mut sse = Sse::default();
        let events = sse.feed(b"data: a\n: ping\ndata: b\r\n\r\n");
        assert_eq!(events, [SseEvent { event: String::new(), data: "a\nb".into() }]);
    }

    #[test]
    fn text_holds_back_a_split_character() {
        let mut held = Vec::new();
        let euro = "\u{20ac}".as_bytes();
        assert_eq!(text(&mut held, &[b'x', euro[0], euro[1]]), "x");
        assert_eq!(held.len(), 2);
        assert_eq!(text(&mut held, &euro[2..]), "\u{20ac}");
        assert!(held.is_empty());
    }

    #[test]
    fn status_errors_read_the_body() {
        let openai = r#"{"error":{"message":"model 'x' not found","type":"api_error"}}"#;
        assert_eq!(status_error(404, openai), "HTTP 404: model 'x' not found");
        assert_eq!(status_error(404, r#"{"error":"no such model"}"#), "HTTP 404: no such model");
        assert_eq!(status_error(502, "Bad gateway\n"), "HTTP 502: Bad gateway");
        assert_eq!(status_error(500, ""), "HTTP 500");
    }
}
