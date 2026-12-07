//! How the layout says the user closed terminals, and whether it still has
//! one (`docs/design/desktop-remote-terminals.md`, "Stage 2: closing").
//!
//! - **The close signal.** `hal.layouts`' close branches (a tab, a pane, a
//!   workspace) publish the terminal references that close removed on
//!   [`CHANNEL`]. The host takes that publish as the signal ([`closed`])
//!   and never keeps it as channel state. A paired computer's terminals go
//!   to `computers::term_close`, this computer's own to
//!   `remote::closing::local_closed`.
//! - **Membership** ([`query`]): the layout's `has-terminals` says whether
//!   it still has a terminal anywhere, in any workspace's panes, tabs or
//!   Back/Forward. Anything amiss answers [`Membership::Unsure`], which
//!   keeps the shell running.

use std::collections::BTreeSet;

use gpui::App;

use super::registry;

/// The channel the layout's close branches publish on.
pub const CHANNEL: &str = "hal.layout-close/v1";
/// Its one key.
pub const KEY: &str = "closed";
/// The layout plugin that publishes it and answers `has-terminals`.
pub const LAYOUTS: &str = "hal.layouts";
/// The most identities one membership query asks about.
pub const MAX_ASKED: usize = 128;
/// The most membership queries between two turns of the run loop: at about
/// 300 µs each at worst (8,192 references, a release build), at most about
/// 2.4 ms a turn. Past it, what's asked is [`Membership::Unsure`].
pub const MAX_SCANS: u8 = 8;

/// Whether the layout still has a terminal (`has-terminals`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Membership {
    Yes,
    No,
    Unsure,
}

impl Membership {
    /// The word the terminal plugin takes.
    pub fn word(self) -> &'static str {
        match self {
            Membership::Yes => "yes",
            Membership::No => "no",
            Membership::Unsure => "unsure",
        }
    }
}

/// `has-terminals`' answer for `count` identities: one word each, `yes`,
/// `no` or `unsure`. Anything else, or another count, is no answer.
pub fn parse_answer(answer: &str, count: usize) -> Option<Vec<Membership>> {
    let words: Vec<Membership> = answer
        .split(' ')
        .filter(|w| !w.is_empty())
        .map(|w| match w {
            "yes" => Some(Membership::Yes),
            "no" => Some(Membership::No),
            "unsure" => Some(Membership::Unsure),
            _ => None,
        })
        .collect::<Option<_>>()?;
    (words.len() == count).then_some(words)
}

/// A terminal as a reference names it, whatever context the reference
/// carries: `server` is empty for this device's own `terminal:<process>`,
/// or a paired computer's id for its `remote:<server>:terminal:<process>`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TermId {
    pub server: String,
    pub process: String,
}

/// The terminal `reference` names, if it names one (not a launcher).
pub fn term_id(reference: &str) -> Option<TermId> {
    if let Some(rest) = reference.strip_prefix("terminal:") {
        let process = rest.split_once("#ctx=").map_or(rest, |(p, _)| p);
        return real_process(process).map(|process| TermId { server: String::new(), process });
    }
    let remote = crate::computers::panels::parse(reference)?;
    let process = remote.reference.strip_prefix("terminal:")?;
    real_process(process).map(|process| TermId { server: remote.server, process })
}

/// `process` if it names a running terminal rather than the launcher.
fn real_process(process: &str) -> Option<String> {
    (!process.is_empty() && process != "new" && !process.contains(':')).then(|| process.to_owned())
}

/// `plugin` published `value` under `key` on [`CHANNEL`]: if it's the
/// layout's list of the references a close removed, each terminal in it
/// is on its way to closing.
pub fn closed(plugin: &str, key: &str, value: &str, cx: &mut App) {
    if plugin != LAYOUTS || key != KEY {
        return;
    }
    let Ok(references) = serde_json::from_str::<Vec<String>>(value) else {
        log!("[layout-close] a close signal that isn't a list of references: ignored");
        return;
    };
    let mut remote = BTreeSet::new();
    for id in references.iter().filter_map(|r| term_id(r)) {
        if id.server.is_empty() {
            crate::remote::closing::local_closed(&id.process, cx);
        } else {
            remote.insert(id);
        }
    }
    if !remote.is_empty() {
        crate::computers::term_close::closed(remote, cx);
    }
}

/// The layout's answer for each `(server, process)` identity, in order:
/// `server` is empty for this computer's own `terminal:<process>`. A
/// headless app has no layout: nothing's in it.
pub fn query(asked: &[(String, String)], cx: &mut App) -> Vec<Membership> {
    if asked.is_empty() {
        return Vec::new();
    }
    let unsure = vec![Membership::Unsure; asked.len()];
    #[cfg(test)]
    if let Some(answer) = tests::ANSWER.get() {
        tests::ASKED.with_borrow_mut(|a| a.extend(asked.iter().cloned()));
        return vec![answer; asked.len()];
    }
    if crate::headless() {
        return vec![Membership::No; asked.len()];
    }
    if asked.len() > MAX_ASKED || cx.windows().is_empty() || !count_scan(cx) {
        return unsure;
    }
    let args: Vec<String> =
        asked.iter().flat_map(|(server, process)| [server.clone(), process.clone()]).collect();
    match registry::call_as_host_quiet(LAYOUTS, "has-terminals", &args, cx) {
        Ok(answer) => parse_answer(&answer, asked.len()).unwrap_or(unsure),
        Err(err) => {
            log!("[layout-close] has-terminals: {err}");
            unsure
        }
    }
}

/// The scans since the run loop last had its turn.
#[derive(Default)]
struct Scans {
    count: u8,
    resetting: bool,
}

impl gpui::Global for Scans {}

/// Count a scan against [`MAX_SCANS`]: whether there's room for it.
fn count_scan(cx: &mut App) -> bool {
    let scans = cx.default_global::<Scans>();
    if scans.count >= MAX_SCANS {
        log!("[layout-close] too many membership scans in one turn: kept running");
        return false;
    }
    scans.count += 1;
    if !scans.resetting {
        scans.resetting = true;
        cx.spawn(async move |cx| {
            cx.update(|cx| *cx.default_global::<Scans>() = Scans::default());
        })
        .detach();
    }
    true
}

#[cfg(test)]
pub mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    thread_local! {
        /// What [`super::query`] answers in a test, for every identity.
        pub static ANSWER: Cell<Option<Membership>> = const { Cell::new(None) };
        /// What it was asked.
        pub static ASKED: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    }

    /// Answer `answer` from now on in this test's thread.
    pub fn answer(answer: Option<Membership>) {
        ANSWER.set(answer);
        ASKED.with_borrow_mut(Vec::clear);
    }

    #[test]
    fn terminal_ids_ignore_context_and_launchers() {
        let local = TermId { server: String::new(), process: "term-1".into() };
        assert_eq!(term_id("terminal:term-1"), Some(local.clone()));
        assert_eq!(term_id("terminal:term-1#ctx={\"a\":1}"), Some(local));
        assert_eq!(term_id("terminal:new"), None);
        assert_eq!(term_id("panel:hal.files/files"), None);
    }

    #[test]
    fn answers_are_one_word_per_identity() {
        let answer = parse_answer("yes no unsure", 3);
        assert_eq!(answer, Some(vec![Membership::Yes, Membership::No, Membership::Unsure]));
        assert_eq!(parse_answer("yes no", 3), None);
        assert_eq!(parse_answer("yes maybe", 2), None);
    }

    #[test]
    fn scans_are_capped_per_turn() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            for _ in 0..MAX_SCANS {
                assert!(count_scan(cx));
            }
            assert!(!count_scan(cx), "past the cap");
        });
        app.run_until_parked();
        app.update(|cx| assert!(count_scan(cx), "the next turn"));
    }
}
