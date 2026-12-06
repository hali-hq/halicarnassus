//! The importer in a worker, off the app's main thread.
//!
//! Listing reads the start and end of every transcript in the config
//! folders (hundreds of files), and importing one reads it whole (tens of
//! MB). On the main thread that was about 30 ticks of 20–30 ms each to list
//! and 13 of 16–22 ms to import a 55 MB transcript. So, when reading files
//! is allowed, the plugin hands the work to the [`Background`] worker,
//! which keeps the [`Scanner`] (and its cache of what it read) and sends
//! back what the host wants as it is: the offers and conversations as JSON,
//! which the plugin passes on without reading them.
//!
//! The plugin supplies the chosen and default Claude config folders from
//! app state and runs T3 Code's `sqlite3`. The worker discovers other
//! Claude profiles in the home folder before reading sessions.
//!
//! Messages to the worker are a kind, a newline and the rest: `scan`
//! (`1` if T3 Code's answer is coming, then the places, see
//! [`Places::to_message`]), `t3` (`sqlite3 -json`'s output), `load` (an
//! offer id). Its answers: `offers\t<done>` and the offers' JSON (done:
//! every transcript read and T3's rows in), `blocked` and why,
//! `deliver\t<id>` then `ok` and the conversation's JSON, or `err` and why.

use std::time::{Duration, Instant};

use hal_sdk::{Worker, host, json::Persist, worker};

use crate::{
    LOAD_CHUNK,
    sources::{Places, Scanner},
    transcript::Reader,
};

/// The worker's name.
pub const WORKER: &str = "importer";

/// Transcripts summarized between looks at the clock.
const FILES_PER_BATCH: usize = 24;
/// How often the offers found so far are sent while listing: the window
/// fills in as they come, without the host reading the list every batch.
const OFFER_EVERY: Duration = Duration::from_millis(150);

/// List `places`; `t3`: T3 Code's rows will follow (see [`t3`]).
pub fn scan(places: &Places, t3: bool) -> String {
    format!("scan\n{}\n{}", u8::from(t3), places.to_message())
}

pub fn t3(json: &str) -> String {
    format!("t3\n{json}")
}

pub fn load(id: &str) -> String {
    format!("load\n{id}")
}

#[derive(Default)]
pub struct Background {
    scanner: Scanner,
}

impl Worker for Background {
    fn message(&mut self, _name: &str, message: String) {
        let (kind, body) = message.split_once('\n').unwrap_or((message.as_str(), ""));
        match kind {
            "scan" => {
                let (t3, places) = body.split_once('\n').unwrap_or((body, ""));
                self.scanner.t3_running = t3 == "1";
                self.scan(Places::from_message(places));
            }
            "t3" => {
                self.scanner.t3_rows(body);
                self.scanner.step(0);
                self.offer(!self.scanner.running);
            }
            "load" => self.load(body),
            _ => {}
        }
    }
}

impl Background {
    fn scan(&mut self, mut places: Places) {
        if let Err(err) = self.scanner.start(&mut places) {
            worker::emit(&format!("blocked\n{err}"));
            return;
        }
        host::log(&format!(
            "[import] looking in {} ({} transcripts to read)",
            places.config_dirs.join(", "),
            self.scanner.pending_len()
        ));
        let mut offered = Instant::now();
        loop {
            let more = self.scanner.step(FILES_PER_BATCH);
            if !more {
                // Not done while T3 Code's rows are still to come.
                self.offer(!self.scanner.running);
                return;
            }
            if offered.elapsed() >= OFFER_EVERY {
                self.offer(false);
                offered = Instant::now();
            }
        }
    }

    /// The offers found so far; `done` once the transcripts are all read
    /// and T3 Code's rows are in.
    fn offer(&self, done: bool) {
        let json = self.scanner.offers().to_json().to_string();
        worker::emit(&format!("offers\t{}\n{json}", u8::from(done)));
    }

    fn load(&self, id: &str) {
        let answer = match self.read(id) {
            Ok(json) => format!("ok\n{json}"),
            Err(err) => format!("err\n{err}"),
        };
        worker::emit(&format!("deliver\t{id}\n{answer}"));
    }

    /// The offer `id`'s conversation, as JSON.
    fn read(&self, id: &str) -> Result<String, String> {
        let session = self
            .scanner
            .session(id)
            .cloned()
            .ok_or_else(|| format!("No Claude Code session {id} was found."))?;
        let mut reader = Reader::default();
        let mut offset = 0;
        loop {
            let chunk = host::read_file_range(&session.path, offset, LOAD_CHUNK)?;
            offset += chunk.len() as u64;
            reader.feed(&chunk);
            if chunk.len() < LOAD_CHUNK as usize {
                break;
            }
        }
        let conversation = crate::Import::conversation(&self.scanner, session, reader)?;
        Ok(conversation.to_json().to_string())
    }
}

/// What the worker sent back.
#[derive(Debug, PartialEq)]
pub enum Answer<'a> {
    /// The offers' JSON; whether the listing is done.
    Offers(&'a str, bool),
    /// Listing couldn't start: why.
    Blocked(&'a str),
    /// An offer, read (its conversation's JSON) or not.
    Deliver(&'a str, Result<&'a str, &'a str>),
}

impl Answer<'_> {
    pub fn parse(text: &str) -> Option<Answer<'_>> {
        let (head, body) = text.split_once('\n').unwrap_or((text, ""));
        let (kind, arg) = head.split_once('\t').unwrap_or((head, ""));
        Some(match kind {
            "offers" => Answer::Offers(body, arg == "1"),
            "blocked" => Answer::Blocked(body),
            "deliver" => {
                let (outcome, rest) = body.split_once('\n').unwrap_or((body, ""));
                Answer::Deliver(arg, if outcome == "ok" { Ok(rest) } else { Err(rest) })
            }
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_read_back() {
        assert_eq!(Answer::parse("offers\t1\n[]"), Some(Answer::Offers("[]", true)));
        assert_eq!(Answer::parse("offers\t0\n[{}]"), Some(Answer::Offers("[{}]", false)));
        assert_eq!(Answer::parse("blocked\nno"), Some(Answer::Blocked("no")));
        assert_eq!(
            Answer::parse("deliver\tabc\nok\n{\"a\":\n1}"),
            Some(Answer::Deliver("abc", Ok("{\"a\":\n1}")))
        );
        assert_eq!(
            Answer::parse("deliver\tabc\nerr\ngone"),
            Some(Answer::Deliver("abc", Err("gone")))
        );
        assert_eq!(Answer::parse("what"), None);
    }

    #[test]
    fn places_go_through() {
        let places = Places {
            home: "/Users/me".into(),
            config_dirs: vec!["/Users/me/.claude".into(), "/Users/me/.claude-work".into()],
        };
        let back = Places::from_message(&places.to_message());
        assert_eq!((back.home, back.config_dirs), (places.home, places.config_dirs));
    }
}
