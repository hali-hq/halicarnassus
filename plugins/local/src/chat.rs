//! OpenAI-compatible chat completions: the request body, and reading the
//! streamed reply (`data: {"choices":[{"delta":…}]}` events) into agent
//! events as it comes, then into one whole reply.
//!
//! Servers differ in small ways, all handled here: Ollama sends a tool
//! call's arguments whole in one chunk, OpenAI in pieces by `index`; Ollama
//! calls thinking `reasoning`, llama.cpp and LM Studio `reasoning_content`;
//! a server that doesn't split thinking out leaves `<think>…</think>` at the
//! start of the text.

use hal_sdk::{
    agent::{BlockKind, Delta, Event},
    json::Value,
    persist,
};

use crate::json::{count, object, string};

/// The effort level that turns thinking on. Any other (`QUICK`, or the
/// "high" a thread may carry from a Claude model) leaves it off: thinking is
/// most of a small model's latency.
pub const THINKING: &str = "thinking";
/// The effort level without thinking. Last in the model's levels, so it's
/// the one the composer starts new threads at (it takes "high" if offered,
/// else the last level).
pub const QUICK: &str = "quick";

/// The body of a `POST …/chat/completions`, streamed. `effort`: the
/// thread's effort ([`THINKING`] turns thinking on).
pub fn request_body(model: &str, messages: &[Value], tools: &Value, effort: Option<&str>) -> Value {
    let reasoning = if effort == Some(THINKING) { "medium" } else { "none" };
    object([
        ("model", string(model)),
        ("messages", Value::Array(messages.to_vec())),
        ("tools", tools.clone()),
        ("stream", Value::Bool(true)),
        ("stream_options", object([("include_usage", Value::Bool(true))])),
        // Ollama, llama.cpp and OpenAI take it; "none" turns thinking off.
        ("reasoning_effort", string(reasoning)),
        ("temperature", Value::Number(0.2)),
    ])
}

/// A tool call the model made.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolCall {
    /// The server's id for it (made up when it gives none).
    pub id: String,
    pub name: String,
    /// Its arguments, as JSON text.
    pub arguments: String,
}
persist!(ToolCall { id, name, arguments });

/// Tokens a request used, as the server reports them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    pub prompt: u64,
    pub completion: u64,
    /// Prompt tokens read from the server's prefix cache.
    pub cached: u64,
}
persist!(Usage { prompt, completion, cached });

/// What kind of block is streaming now.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Open {
    #[default]
    None,
    Thinking,
    Text,
}

/// One streamed reply, as it arrives.
#[derive(Clone, Debug, Default)]
pub struct Stream {
    /// The id its agent events carry.
    pub message_id: String,
    pub text: String,
    pub thinking: String,
    pub calls: Vec<ToolCall>,
    /// `stop`, `tool_calls`, `length`, … once the server says.
    pub finish: Option<String>,
    pub usage: Option<Usage>,
    /// An error the server sent inside the stream.
    pub error: Option<String>,
    /// Blocks started so far (the next block's index).
    blocks: u64,
    open: Open,
    started: bool,
}

impl Stream {
    pub fn new(message_id: String) -> Self {
        Stream { message_id, ..Stream::default() }
    }

    /// Read one SSE event's `data`; returns the events to stream.
    pub fn feed(&mut self, data: &str) -> Vec<Event> {
        let Some(chunk) = Value::parse(data) else { return Vec::new() };
        let mut events = Vec::new();
        if let Some(error) = chunk.get("error").filter(|e| !e.is_null()) {
            let message = error.get("message").or(Some(error)).and_then(Value::as_str);
            self.error = Some(message.map_or_else(|| error.to_string(), str::to_owned));
        }
        if let Some(usage) = chunk.get("usage").filter(|u| !u.is_null()) {
            let n = |v: Option<&Value>| v.and_then(Value::as_f64).map_or(0, count);
            self.usage = Some(Usage {
                prompt: n(usage.get("prompt_tokens")),
                completion: n(usage.get("completion_tokens")),
                cached: n(usage.get("prompt_tokens_details").and_then(|d| d.get("cached_tokens"))),
            });
        }
        let Some(choice) = chunk.get("choices").and_then(Value::as_array).and_then(|c| c.first())
        else {
            return events;
        };
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish = Some(reason.to_owned());
        }
        let Some(delta) = choice.get("delta") else { return events };
        let text = |key: &str| delta.get(key).and_then(Value::as_str).filter(|t| !t.is_empty());
        if let Some(thinking) = text("reasoning").or_else(|| text("reasoning_content")) {
            self.thinking.push_str(thinking);
            self.stream(&mut events, Open::Thinking, thinking);
        }
        if let Some(content) = text("content") {
            self.text.push_str(content);
            self.stream(&mut events, Open::Text, content);
        }
        for call in delta.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
            self.tool_call(call);
        }
        events
    }

    /// Stream `piece` into a block of kind `kind`, starting one if need be.
    fn stream(&mut self, events: &mut Vec<Event>, kind: Open, piece: &str) {
        if !self.started {
            self.started = true;
            events.push(Event::MessageStart { message_id: self.message_id.clone() });
        }
        if self.open != kind {
            self.close(events);
            self.open = kind;
            let kind = if kind == Open::Thinking { BlockKind::Thinking } else { BlockKind::Text };
            events.push(Event::BlockStart { index: self.blocks, kind });
            self.blocks += 1;
        }
        let delta = match kind {
            Open::Thinking => Delta::Thinking(piece.to_owned()),
            _ => Delta::Text(piece.to_owned()),
        };
        events.push(Event::BlockDelta { index: self.blocks - 1, delta });
    }

    fn close(&mut self, events: &mut Vec<Event>) {
        if self.open != Open::None {
            events.push(Event::BlockStop { index: self.blocks - 1 });
            self.open = Open::None;
        }
    }

    /// A piece of a tool call: whole (Ollama) or in parts by `index` (OpenAI).
    fn tool_call(&mut self, call: &Value) {
        let index =
            call.get("index").and_then(Value::as_f64).and_then(|i| usize::try_from(count(i)).ok());
        let function = call.get("function");
        let field = |v: Option<&Value>, key: &str| {
            v.and_then(|v| v.get(key)).and_then(Value::as_str).map(str::to_owned)
        };
        let id = field(Some(call), "id");
        let name = field(function, "name");
        // Ollama's native API sends arguments as an object; OpenAI's as text.
        let arguments = function.and_then(|f| f.get("arguments")).map(|a| match a {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        });
        let at = match index {
            Some(i) if i < self.calls.len() => i,
            // A new call: by its index, else after the last one.
            _ => {
                self.calls.push(ToolCall::default());
                self.calls.len() - 1
            }
        };
        let entry = &mut self.calls[at];
        if let Some(id) = id.filter(|i| !i.is_empty()) {
            entry.id = id;
        }
        if let Some(name) = name.filter(|n| !n.is_empty()) {
            entry.name = name;
        }
        if let Some(arguments) = arguments {
            entry.arguments.push_str(&arguments);
        }
    }

    /// The stream ended: close what's open, and tidy the reply up (thinking
    /// left in the text, calls without ids).
    pub fn finish(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        self.close(&mut events);
        if let Some((thinking, text)) = split_think(&self.text) {
            self.thinking.push_str(&thinking);
            self.text = text;
        }
        self.text = self.text.trim().to_owned();
        self.calls.retain(|c| !c.name.is_empty());
        // Every call needs an id of its own: results and answers find calls
        // by it. Make one up for a call with none, or one used already.
        let mut seen = std::collections::BTreeSet::new();
        for (ix, call) in self.calls.iter_mut().enumerate() {
            if call.id.is_empty() || !seen.insert(call.id.clone()) {
                call.id = format!("{}-call-{ix}", self.message_id);
                seen.insert(call.id.clone());
            }
        }
        events
    }

    /// The reply as an assistant message, to send back with the next request.
    pub fn message(&self) -> Value {
        let mut fields = vec![("role", string("assistant")), ("content", string(&self.text))];
        if !self.calls.is_empty() {
            let calls = self
                .calls
                .iter()
                .map(|c| {
                    object([
                        ("id", string(&c.id)),
                        ("type", string("function")),
                        (
                            "function",
                            object([
                                ("name", string(&c.name)),
                                ("arguments", string(&c.arguments)),
                            ]),
                        ),
                    ])
                })
                .collect();
            fields.push(("tool_calls", Value::Array(calls)));
        }
        Value::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
    }
}

/// `<think>…</think>` at the start of `text`: (thinking, the rest).
fn split_think(text: &str) -> Option<(String, String)> {
    let rest = text.trim_start().strip_prefix("<think>")?;
    let (thinking, after) = rest.split_once("</think>")?;
    Some((thinking.trim().to_owned(), after.trim_start().to_owned()))
}

/// The models a server lists (`GET …/models`): their ids, in its order.
pub fn model_ids(body: &str) -> Option<Vec<String>> {
    let value = Value::parse(body)?;
    let data = value.get("data").or_else(|| value.get("models"))?.as_array()?;
    Some(
        data.iter()
            .filter_map(|m| m.get("id").or_else(|| m.get("name")).and_then(Value::as_str))
            .map(str::to_owned)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use hal_sdk::http::Sse;

    /// Feed a recorded stream through, as the plugin does.
    fn replay(name: &str, recorded: &str) -> (Stream, Vec<Event>) {
        let mut stream = Stream::new(name.into());
        let mut sse = Sse::default();
        let mut events = Vec::new();
        for event in sse.feed(recorded.as_bytes()) {
            if event.is_done() {
                break;
            }
            events.extend(stream.feed(&event.data));
        }
        events.extend(stream.finish());
        (stream, events)
    }

    #[test]
    fn text_streams_as_one_block() {
        let (stream, events) = replay("m", include_str!("../tests/recorded/text.sse"));
        assert_eq!(stream.text, "Hello, there you are.");
        assert!(stream.calls.is_empty());
        assert_eq!(stream.finish.as_deref(), Some("stop"));
        assert_eq!(stream.usage, Some(Usage { prompt: 26, completion: 6, cached: 0 }));
        assert_eq!(events[0], Event::MessageStart { message_id: "m".into() });
        assert_eq!(events[1], Event::BlockStart { index: 0, kind: BlockKind::Text });
        assert_eq!(events.last(), Some(&Event::BlockStop { index: 0 }));
    }

    #[test]
    fn a_tool_call_arrives_whole() {
        let (stream, events) = replay("m", include_str!("../tests/recorded/tool.sse"));
        assert_eq!(stream.calls.len(), 1);
        assert_eq!(stream.calls[0].name, "read_file");
        assert_eq!(stream.calls[0].id, "call_gke60e5c");
        let args = Value::parse(&stream.calls[0].arguments).unwrap();
        assert_eq!(
            args.get("path").and_then(Value::as_str),
            Some("/Users/pi/git/halicarnassus/README.md")
        );
        assert_eq!(stream.finish.as_deref(), Some("tool_calls"));
        assert!(events.is_empty(), "no text to stream: {events:?}");
        let message = stream.message();
        assert_eq!(message.get("tool_calls").and_then(Value::as_array).map(Vec::len), Some(1));
    }

    #[test]
    fn thinking_then_text() {
        let (stream, events) = replay("m", include_str!("../tests/recorded/think-escalate.sse"));
        assert!(stream.thinking.starts_with("The user wants"), "{}", stream.thinking);
        assert!(!stream.text.is_empty());
        let starts: Vec<&BlockKind> = events
            .iter()
            .filter_map(|e| match e {
                Event::BlockStart { kind, .. } => Some(kind),
                _ => None,
            })
            .collect();
        assert_eq!(starts, [&BlockKind::Thinking, &BlockKind::Text]);
    }

    #[test]
    fn tool_calls_in_pieces_are_joined() {
        let mut stream = Stream::new("m".into());
        for data in [
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"escalate","arguments":"{\"rea"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"son\":\"big\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"name":"read_file","arguments":"{}"}}]}}]}"#,
        ] {
            stream.feed(data);
        }
        stream.finish();
        assert_eq!(stream.calls[0].arguments, r#"{"reason":"big"}"#);
        assert_eq!(stream.calls[1].id, "m-call-1");
    }

    #[test]
    fn repeated_call_ids_are_made_unique() {
        let mut stream = Stream::new("m".into());
        stream.feed(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c","function":{"name":"a"}},{"index":1,"id":"c","function":{"name":"b"}}]}}]}"#,
        );
        stream.finish();
        let ids: Vec<&str> = stream.calls.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["c", "m-call-1"]);
    }

    #[test]
    fn think_tags_in_text_become_thinking() {
        let mut stream = Stream::new("m".into());
        stream.feed(r#"{"choices":[{"delta":{"content":"<think>hm</think>\n\nHi"}}]}"#);
        stream.finish();
        assert_eq!((stream.thinking.as_str(), stream.text.as_str()), ("hm", "Hi"));
    }

    #[test]
    fn thinking_is_opt_in() {
        let effort = |e| request_body("m", &[], &Value::Null, e).get("reasoning_effort").cloned();
        assert_eq!(effort(None), Some(string("none")));
        assert_eq!(effort(Some("high")), Some(string("none")));
        assert_eq!(effort(Some(THINKING)), Some(string("medium")));
    }

    #[test]
    fn lists_models() {
        let ids = model_ids(include_str!("../tests/recorded/models.json")).unwrap();
        assert!(ids.contains(&"qwen3.5:4b".to_owned()));
        assert_eq!(model_ids("nope"), None);
    }

    #[test]
    fn errors_read_as_the_server_says() {
        let body = include_str!("../tests/recorded/err-model.txt");
        let body = body.lines().next().unwrap();
        assert_eq!(hal_sdk::http::status_error(404, body), "HTTP 404: model 'nope:1b' not found");
    }
}
