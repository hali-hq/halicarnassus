//! Reading `.tasks/` in a worker, off the app's main thread.
//!
//! A reload lists the folder and reads the issue files that changed. Each is
//! a call into the host, and on the main thread they add up: about 16 ms
//! for a first read of 218 issues, and much more while the Mac's file
//! checks are slow after it wakes (T-y0yc froze the window that way). So
//! the plugin posts [`request`] to the [`Scanner`] worker, which lists the
//! folder and reads what changed since the plugin last read it, and sends
//! the files back ([`Scan`]); the plugin only parses them.

use std::collections::{BTreeMap, HashMap};

use hal_sdk::{Worker, host, json::Value, worker};

use crate::store::{self, Entry, Issue};

/// The worker's name.
pub const WORKER: &str = "scan";

/// What to ask the worker for `dir`: the files read already, which it
/// needn't read again if they haven't changed.
pub fn request(dir: &str) -> String {
    let known = store::known(dir)
        .into_iter()
        .map(|(name, size, modified)| {
            Value::Array(vec![Value::String(name), number(size), number(modified)])
        })
        .collect();
    object([("dir", Value::String(dir.to_owned())), ("known", Value::Array(known))]).to_string()
}

/// The worker: one scan per message.
#[derive(Default)]
pub struct Scanner;

impl Worker for Scanner {
    fn message(&mut self, _name: &str, message: String) {
        let request = Value::parse(&message);
        let dir = request.as_ref().and_then(|r| r.get("dir")?.as_str()).unwrap_or_default();
        let known: HashMap<&str, (u64, u64)> = request
            .as_ref()
            .and_then(|r| r.get("known")?.as_array())
            .into_iter()
            .flatten()
            .filter_map(|k| {
                let k = k.as_array()?;
                Some((k.first()?.as_str()?, (int(k.get(1)?)?, int(k.get(2)?)?)))
            })
            .collect();
        worker::emit(&scan(dir, &known).to_string());
    }
}

/// List `dir` and read the issue files not in `known` as they are now.
fn scan(dir: &str, known: &HashMap<&str, (u64, u64)>) -> Value {
    let mut fields = vec![("dir", Value::String(dir.to_owned()))];
    let entries = match host::read_folder(dir) {
        Ok(entries) => entries,
        Err(err) => {
            fields.push(("error", Value::String(err)));
            return object(fields);
        }
    };
    let now = host::now();
    let mut listed = Vec::new();
    let mut files = BTreeMap::new();
    let mut failed = BTreeMap::new();
    for entry in entries.into_iter().map(Entry::from) {
        let unchanged =
            known.get(entry.name.as_str()).is_some_and(|&(size, m)| entry.unchanged(size, m, now));
        if entry.is_issue() && !unchanged {
            match host::read_file(&format!("{dir}/{}", entry.name)) {
                Ok(bytes) => {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    files.insert(entry.name.clone(), Value::String(text));
                }
                Err(err) => {
                    failed.insert(entry.name.clone(), Value::String(err));
                }
            }
        }
        listed.push(Value::Array(vec![
            Value::String(entry.name),
            Value::Bool(entry.is_dir),
            number(entry.size),
            number(entry.modified),
        ]));
    }
    fields.push(("entries", Value::Array(listed)));
    fields.push(("files", Value::Object(files)));
    fields.push(("failed", Value::Object(failed)));
    object(fields)
}

/// What the worker sent back.
pub struct Scan {
    pub dir: String,
    /// The folder couldn't be listed (there's none, say).
    pub error: Option<String>,
    entries: Vec<Entry>,
    /// What it read, by file name: the text, or why it couldn't.
    files: HashMap<String, Result<Vec<u8>, String>>,
}

impl Scan {
    pub fn parse(text: &str) -> Option<Scan> {
        let v = Value::parse(text)?;
        let dir = v.get("dir")?.as_str()?.to_owned();
        let error = v.get("error").and_then(Value::as_str).map(str::to_owned);
        let entries = v
            .get("entries")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let e = e.as_array()?;
                Some(Entry {
                    name: e.first()?.as_str()?.to_owned(),
                    is_dir: e.get(1)?.as_bool()?,
                    size: int(e.get(2)?)?,
                    modified: int(e.get(3)?)?,
                })
            })
            .collect();
        let mut files = HashMap::new();
        let texts = v.get("files").and_then(Value::as_object).into_iter().flatten();
        for (name, text) in texts {
            files.insert(name.clone(), Ok(text.as_str()?.as_bytes().to_vec()));
        }
        let failures = v.get("failed").and_then(Value::as_object).into_iter().flatten();
        for (name, err) in failures {
            files.insert(name.clone(), Err(err.as_str()?.to_owned()));
        }
        Some(Scan { dir, error, entries, files })
    }

    /// Its issues, newest first, and the files that couldn't be read. A
    /// file it didn't read that changed since (the plugin read it in the
    /// meantime) is read here.
    pub fn load(mut self) -> (Vec<Issue>, Vec<String>) {
        if self.error.is_some() {
            return (Vec::new(), Vec::new());
        }
        let prefix = format!("{}/", self.dir);
        store::load_listed(&self.dir, &self.entries, |path| {
            let name = path.strip_prefix(&prefix).unwrap_or(path);
            self.files.remove(name).unwrap_or_else(|| host::read_file(path))
        })
    }
}

fn object<'a>(fields: impl IntoIterator<Item = (&'a str, Value)>) -> Value {
    Value::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

/// Sizes and times as JSON numbers: exact up to 2^53, far past any file's.
#[expect(clippy::cast_precision_loss, reason = "exact below 2^53")]
fn number(n: u64) -> Value {
    Value::Number(n as f64)
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "whole, non-negative")]
fn int(v: &Value) -> Option<u64> {
    let n = v.as_f64()?;
    (n >= 0. && n.fract() == 0.).then_some(n as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_worker_sent() {
        let sent = object([
            ("dir", Value::String("/r/.tasks".into())),
            (
                "entries",
                Value::Array(vec![Value::Array(vec![
                    Value::String("T-aaaa.json".into()),
                    Value::Bool(false),
                    number(12),
                    number(1_795_310_495),
                ])]),
            ),
            ("files", object([("T-aaaa.json", Value::String("{}".into()))])),
            ("failed", object([("T-bbbb.json", Value::String("gone".into()))])),
        ]);
        let scan = Scan::parse(&sent.to_string()).unwrap();
        assert_eq!(scan.dir, "/r/.tasks");
        assert_eq!(scan.error, None);
        assert_eq!(
            scan.entries,
            [Entry {
                name: "T-aaaa.json".into(),
                is_dir: false,
                size: 12,
                modified: 1_795_310_495
            }]
        );
        assert_eq!(scan.files["T-aaaa.json"], Ok(b"{}".to_vec()));
        assert_eq!(scan.files["T-bbbb.json"], Err("gone".into()));
    }

    #[test]
    fn a_folder_it_couldnt_list_is_an_error() {
        let sent = object([
            ("dir", Value::String("/r/.tasks".into())),
            ("error", Value::String("no such folder".into())),
        ]);
        let scan = Scan::parse(&sent.to_string()).unwrap();
        assert_eq!(scan.error.as_deref(), Some("no such folder"));
    }
}
