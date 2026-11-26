//! The account endpoint can omit a thread's billing. Codex still writes
//! cumulative token counts into its local rollout. Fetch a bounded tail on a
//! worker only when the drawer is opened. Forks can contain parent records.
use crate::rpc::{object, string};
use hal_sdk::{
    host,
    json::Value,
    worker::{self, Worker},
};

#[derive(Default)]
pub struct Recorded;

impl Worker for Recorded {
    fn message(&mut self, _: &str, message: String) {
        let Some(request) = Value::parse(&message) else { return };
        let Some(path) = request.get("path").and_then(Value::as_str) else { return };
        let Some(thread) = request.get("session").and_then(Value::as_str) else { return };
        let Some((dir, file)) = path.rsplit_once('/') else { return };
        let size = host::read_folder(dir)
            .ok()
            .and_then(|entries| entries.into_iter().find(|e| e.name == file))
            .map(|e| e.size);
        let Some(size) = size else { return };
        const TAIL: u32 = 1024 * 1024;
        let Ok(bytes) = host::read_file_range(path, size.saturating_sub(u64::from(TAIL)), TAIL)
        else {
            return;
        };
        if let Some(label) = totals(&bytes, thread) {
            worker::emit(
                &object([
                    ("session", string(thread)),
                    ("tokens", string(&label)),
                    ("request", request.get("request").cloned().unwrap_or(Value::Null)),
                ])
                .to_string(),
            );
        }
    }
}

fn totals(bytes: &[u8], thread: &str) -> Option<String> {
    String::from_utf8_lossy(bytes).lines().rev().find_map(|line| {
        if !line.contains("\"token_usage_record\"") {
            return None;
        }
        let record = Value::parse(line)?;
        if record.get("type")?.as_str()? != "token_usage_record" {
            return None;
        }
        let p = record.get("payload")?;
        if p.get("thread_id")?.as_str()? != thread {
            return None;
        }
        let usage = p.get("thread_token_usage")?;
        let n = |key| usage.get(key)?.as_f64().filter(|n| *n >= 0.).map(|n| format!("{n:.0}"));
        Some(format!(
            "{} tokens · {} input ({} cached) · {} output",
            n("total_tokens")?,
            n("input_tokens")?,
            n("cached_input_tokens")?,
            n("output_tokens")?
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inherited_and_partial_records_do_not_count_against_a_child() {
        let bytes = br#"a partial line
{"type":"token_usage_record","payload":{"thread_id":"child","thread_token_usage":{"total_tokens":12,"input_tokens":10,"cached_input_tokens":8,"output_tokens":2}}}
{"type":"token_usage_record","payload":{"thread_id":"parent","thread_token_usage":{"total_tokens":200,"input_tokens":180,"cached_input_tokens":100,"output_tokens":20}}}
{"type":"token_usage_record"
"#;
        assert_eq!(
            totals(bytes, "child").as_deref(),
            Some("12 tokens · 10 input (8 cached) · 2 output")
        );
        assert_eq!(totals(bytes, "missing"), None);
    }
}
