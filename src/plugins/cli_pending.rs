//! `hal call` waits for a plugin's pending operation (T-c2ti).
//!
//! A plugin method that has started work it can't finish within the call
//! answers with a first line of exactly `hal-pending/1 <result-method>
//! <op-id>` (`hal_sdk::pending`). `hal call` then asks
//! `<plugin> <result-method> <op-id>` again, as the same caller and without
//! asking the user again (the first command was already allowed), backing
//! off from 250 ms to 2 s, until the answer's first line isn't a pending one,
//! and prints that answer. After [`DEADLINE`] it stops and says how to look
//! later. Any other answer, and any failure, is printed as it is.
//!
//! Each poll is its own short update on the main thread; nothing holds it
//! between polls. Waiters are capped, overall and per plugin: past the cap
//! the call says at once how to look later.

use std::{cell::RefCell, collections::HashMap, time::Duration};

use gpui::{App, AsyncApp};

use super::{
    cli::{Reply, fail},
    config::UiConfig,
    registry,
    runtime::t::Caller,
    toolchain::shell_quote,
};

/// What starts a pending answer's first line. Versioned: a change in what
/// follows takes a new one.
pub const PREFIX: &str = "hal-pending/1 ";
/// How long `hal call` waits at most, from the first call: under the 60 s
/// a tool call may take in Codex.
pub const DEADLINE: Duration = Duration::from_secs(45);
/// The first wait between polls, doubling up to [`LONGEST_WAIT`].
const FIRST_WAIT: Duration = Duration::from_millis(250);
const LONGEST_WAIT: Duration = Duration::from_secs(2);
/// `hal call`s waiting at once, in all.
const MAX_WAITERS: usize = 32;
/// `hal call`s waiting at once on one plugin.
const MAX_WAITERS_PER_PLUGIN: usize = 8;

/// A pending answer's first line: the method to ask and the operation.
#[derive(Debug, PartialEq, Eq)]
pub struct Pending<'a> {
    pub method: &'a str,
    pub op: &'a str,
}

/// The pending operation `output` names, when its first line is exactly
/// `hal-pending/1 <result-method> <op-id>`: two words, single spaces.
pub fn parse(output: &str) -> Option<Pending<'_>> {
    let line = output.split('\n').next().unwrap_or_default();
    let (method, op) = line.strip_prefix(PREFIX)?.split_once(' ')?;
    let word = |w: &str| !w.is_empty() && !w.contains(char::is_whitespace);
    (word(method) && word(op) && !method.starts_with('-')).then_some(Pending { method, op })
}

/// What a poll found.
pub enum Polled {
    /// The plugin's answer, pending or not.
    Answer(Result<String, String>),
    /// No instance answers now (reloading, or restarting after a crash):
    /// ask again later.
    NotLoaded,
    /// The plugin is gone (removed or turned off): why.
    Gone(String),
}

/// Ask `plugin` about `pending` once, as `hal call` would, as `caller`.
pub fn poll(plugin: &str, pending: &Pending<'_>, caller: &Caller, cx: &mut App) -> Polled {
    if let Err(why) = registry::resolve_id(plugin, cx) {
        return Polled::Gone(why);
    }
    // Turned off: it won't answer again until the user turns it back on.
    if cx.global::<UiConfig>().disabled.contains(plugin) {
        return Polled::Gone(format!("{plugin} is turned off."));
    }
    if registry::instance(plugin, cx).is_none() {
        return Polled::NotLoaded;
    }
    let args = [pending.op.to_owned()];
    Polled::Answer(registry::call_method(plugin, pending.method, &args, caller, cx))
}

/// Wait on `first`, the pending answer `plugin` gave (see [`parse`]),
/// polling with `poll` (an update of its own each time) until it answers
/// something else or [`DEADLINE`], counted from `started`, passes.
pub async fn wait(
    plugin: &str,
    first: &str,
    started: std::time::Instant,
    cx: &mut AsyncApp,
    mut poll: impl FnMut(&Pending<'_>, &mut App) -> Polled,
) -> Option<Reply> {
    let pending = parse(first)?;
    let Some(_seat) = Seat::take(plugin) else {
        return Some(fail(format!(
            "{}\nToo many `hal call`s are waiting already, so this one doesn't.\n{}",
            first.trim_end(),
            check_later(plugin, &pending)
        )));
    };
    let deadline = started + DEADLINE;
    let mut gap = FIRST_WAIT;
    let mut last = first.to_owned();
    loop {
        let left = deadline.saturating_duration_since(cx.background_executor().now());
        if left.is_zero() {
            return Some(fail(format!(
                "{}\nStill running after {} s.\n{}",
                last.trim_end(),
                DEADLINE.as_secs(),
                check_later(plugin, &pending)
            )));
        }
        cx.background_executor().timer(gap.min(left)).await;
        gap = (gap * 2).min(LONGEST_WAIT);
        match cx.update(|cx| poll(&pending, cx)) {
            Polled::NotLoaded => {}
            Polled::Gone(why) => {
                return Some(fail(format!(
                    "{why}\nIt went away while `hal call` waited on {}.",
                    pending.op
                )));
            }
            Polled::Answer(Ok(out)) if parse(&out).is_some() => last = out,
            Polled::Answer(Ok(out)) => return Some(super::cli::ok(out)),
            Polled::Answer(Err(err)) => return Some(fail(err)),
        }
    }
}

/// How to look at `pending` later.
fn check_later(plugin: &str, pending: &Pending<'_>) -> String {
    format!(
        "Check it with: hal call {} {} {}",
        shell_quote(plugin),
        shell_quote(pending.method),
        shell_quote(pending.op)
    )
}

thread_local! {
    /// Waiting `hal call`s per plugin. They all run on the main thread.
    static WAITERS: RefCell<HashMap<String, usize>> = RefCell::new(HashMap::new());
}

/// A waiting `hal call`'s place under the caps, given back when it ends,
/// however it ends (a dropped future included).
struct Seat(String);

impl Seat {
    fn take(plugin: &str) -> Option<Self> {
        WAITERS.with_borrow_mut(|waiters| {
            let all: usize = waiters.values().sum();
            let mine = waiters.get(plugin).copied().unwrap_or(0);
            if all >= MAX_WAITERS || mine >= MAX_WAITERS_PER_PLUGIN {
                return None;
            }
            waiters.insert(plugin.to_owned(), mine + 1);
            Some(Seat(plugin.to_owned()))
        })
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        WAITERS.with_borrow_mut(|waiters| {
            if let Some(n) = waiters.get_mut(&self.0) {
                *n -= 1;
                if *n == 0 {
                    waiters.remove(&self.0);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use super::*;

    /// The SDK writes what the host reads: they mustn't drift apart.
    #[test]
    fn the_sdk_agrees() {
        let sdk = include_str!("../../plugins/sdk/src/pending.rs");
        assert!(sdk.contains(&format!("pub const PREFIX: &str = {PREFIX:?};")));
        assert!(sdk.contains(&format!("pub const DEADLINE_SECS: u64 = {};", DEADLINE.as_secs())));
    }

    #[test]
    fn a_poll_tells_a_plugin_gone_or_off_from_one_not_loaded() {
        use super::super::registry::{
            Origin,
            tests::{entry, registry},
        };
        let app = gpui::TestAppContext::single();
        let caller = Caller { plugin: None, thread: None, cwd: "/".into() };
        let pending = Pending { method: "result", op: "op-7" };
        let polled = |cx: &mut App| match poll("user.p", &pending, &caller, cx) {
            Polled::Answer(_) => "answer".to_owned(),
            Polled::NotLoaded => "not loaded".to_owned(),
            Polled::Gone(why) => why,
        };
        app.update(|cx| {
            cx.set_global(UiConfig::default());
            cx.set_global(registry(vec![entry("p", Origin::User, "user.p")]));
            assert_eq!(polled(cx), "not loaded", "no instance yet: a reload");
            cx.global_mut::<UiConfig>().disabled.insert("user.p".into());
            assert_eq!(polled(cx), "user.p is turned off.");
            cx.set_global(registry(Vec::new()));
            assert!(polled(cx).contains("no plugin"), "removed");
        });
    }

    #[test]
    fn only_an_exact_first_line_is_pending() {
        let p = |s| parse(s).map(|p| (p.method, p.op));
        assert_eq!(p("hal-pending/1 issue-result op-1"), Some(("issue-result", "op-1")));
        assert_eq!(p("hal-pending/1 r op\nCreating…"), Some(("r", "op")));
        for literal in [
            "",
            "hal-pending/1",
            "hal-pending/1 ",
            "hal-pending/1 r",
            "hal-pending/1 r ",
            "hal-pending/1 r op extra",
            "hal-pending/1  r op",
            "hal-pending/1 r\top",
            "hal-pending/1 --help op",
            "hal-pending/2 r op",
            " hal-pending/1 r op",
            "HAL-PENDING/1 r op",
            "done\nhal-pending/1 r op",
            "hal-pending/1 r op\r",
        ] {
            assert_eq!(p(literal), None, "{literal:?}");
        }
    }

    /// How a `wait` ended so far.
    enum Ended {
        Waiting,
        /// Not a pending answer: `hal call` prints the first one.
        NotPending,
        Replied(Reply),
    }

    /// A `wait` on `first` running, with `answers` given in turn by its
    /// polls (then [`Polled::NotLoaded`]), and how many polls it made.
    struct Run {
        reply: Rc<RefCell<Ended>>,
        polls: Rc<Cell<usize>>,
        app: gpui::TestAppContext,
    }

    fn start(plugin: &'static str, first: &'static str, answers: Vec<Polled>) -> Run {
        let app = gpui::TestAppContext::single();
        start_in(&app, plugin, first, answers)
    }

    fn start_in(
        app: &gpui::TestAppContext,
        plugin: &'static str,
        first: &'static str,
        answers: Vec<Polled>,
    ) -> Run {
        let reply = Rc::new(RefCell::new(Ended::Waiting));
        let polls = Rc::new(Cell::new(0));
        let mut answers = answers.into_iter();
        let (r, n) = (reply.clone(), polls.clone());
        let started = app.executor().now();
        app.to_async()
            .spawn(async move |cx| {
                let out = wait(plugin, first, started, cx, |pending, _| {
                    assert_eq!((pending.method, pending.op), ("result", "op-7"));
                    n.set(n.get() + 1);
                    answers.next().unwrap_or(Polled::NotLoaded)
                })
                .await;
                *r.borrow_mut() = out.map_or(Ended::NotPending, Ended::Replied);
            })
            .detach();
        app.run_until_parked();
        Run { reply, polls, app: app.clone() }
    }

    impl Run {
        fn advance(&self, by: Duration) {
            self.app.executor().advance_clock(by);
            self.app.run_until_parked();
        }

        /// Its reply (`None`: still waiting).
        fn reply(&self) -> Option<(bool, String)> {
            match &*self.reply.borrow() {
                Ended::Waiting => None,
                Ended::NotPending => panic!("not a pending answer"),
                Ended::Replied(r) => Some((r.ok, r.output.clone())),
            }
        }
    }

    fn pending() -> Polled {
        Polled::Answer(Ok("hal-pending/1 result op-7\nStill writing.".into()))
    }

    #[test]
    fn a_pending_answer_resolves_after_a_few_polls_with_backoff() {
        let run = start(
            "p",
            "hal-pending/1 result op-7",
            vec![pending(), pending(), Polled::Answer(Ok("Created #12.".into()))],
        );
        // Nothing polls inside the first call's update, or before the first wait.
        assert_eq!(run.polls.get(), 0);
        run.advance(Duration::from_millis(249));
        assert_eq!(run.polls.get(), 0);
        run.advance(Duration::from_millis(1));
        assert_eq!(run.polls.get(), 1, "after 250 ms");
        run.advance(Duration::from_millis(499));
        assert_eq!(run.polls.get(), 1, "then 500 ms");
        run.advance(Duration::from_millis(1));
        assert_eq!(run.polls.get(), 2);
        assert_eq!(run.reply(), None);
        run.advance(Duration::from_secs(1));
        assert_eq!(run.polls.get(), 3);
        assert_eq!(run.reply(), Some((true, "Created #12.".into())));
    }

    #[test]
    fn the_deadline_says_how_to_check_later() {
        let run = start("p", "hal-pending/1 result op-7", Vec::new());
        for _ in 0..50 {
            run.advance(Duration::from_secs(1));
        }
        let (ok, out) = run.reply().expect("gave up");
        assert!(!ok);
        assert!(out.contains("Still running after 45 s."), "{out}");
        assert!(out.ends_with("Check it with: hal call p result op-7"), "{out}");
        // 250 ms, 500 ms, 1 s, then every 2 s up to 45 s, the last cut short.
        assert_eq!(run.polls.get(), 3 + 22);
    }

    #[test]
    fn the_deadline_keeps_what_the_plugin_last_said() {
        let run = start("p", "hal-pending/1 result op-7", vec![pending()]);
        run.advance(DEADLINE);
        let (_, out) = run.reply().expect("gave up");
        assert!(out.starts_with("hal-pending/1 result op-7\nStill writing.\nStill running"));
    }

    #[test]
    fn a_reload_mid_wait_keeps_waiting_and_a_removal_ends_it() {
        let run = start(
            "p",
            "hal-pending/1 result op-7",
            vec![pending(), Polled::NotLoaded, Polled::Answer(Ok("Done.".into()))],
        );
        run.advance(DEADLINE);
        assert_eq!(run.reply(), Some((true, "Done.".into())));

        let run = start(
            "p",
            "hal-pending/1 result op-7",
            vec![pending(), Polled::Gone("There's no plugin “p”.".into())],
        );
        run.advance(DEADLINE);
        let (ok, out) = run.reply().expect("ended");
        assert!(!ok);
        assert!(out.starts_with("There's no plugin “p”."), "{out}");
    }

    #[test]
    fn a_failure_is_the_answer() {
        let run = start(
            "p",
            "hal-pending/1 result op-7",
            vec![Polled::Answer(Err("hal-pending/1 result op-7".into()))],
        );
        run.advance(DEADLINE);
        assert_eq!(run.reply(), Some((false, "hal-pending/1 result op-7".into())));
        assert_eq!(run.polls.get(), 1);
    }

    #[test]
    fn literal_output_is_not_waited_on() {
        let run = start("p", "Created #12.", Vec::new());
        assert!(matches!(*run.reply.borrow(), Ended::NotPending), "printed as it is");
        assert_eq!(run.polls.get(), 0);
    }

    #[test]
    fn waiters_are_capped_per_plugin_and_in_all() {
        let app = gpui::TestAppContext::single();
        let waiting: Vec<Run> = (0..MAX_WAITERS_PER_PLUGIN)
            .map(|_| start_in(&app, "p", "hal-pending/1 result op-7", Vec::new()))
            .collect();
        let over = start_in(&app, "p", "hal-pending/1 result op-7", Vec::new());
        let (ok, out) = over.reply().expect("turned away at once");
        assert!(!ok);
        assert!(out.contains("Too many"), "{out}");
        assert!(out.ends_with("Check it with: hal call p result op-7"), "{out}");
        assert_eq!(over.polls.get(), 0);

        // Other plugins wait until the overall cap.
        let others: Vec<Run> = (MAX_WAITERS_PER_PLUGIN..MAX_WAITERS)
            .map(|i| {
                let plugin: &'static str = Box::leak(format!("q{}", i / 4).into_boxed_str());
                start_in(&app, plugin, "hal-pending/1 result op-7", Vec::new())
            })
            .collect();
        assert!(others.iter().all(|r| r.reply().is_none()));
        let full = start_in(&app, "z", "hal-pending/1 result op-7", Vec::new());
        assert!(full.reply().is_some_and(|(_, out)| out.contains("Too many")));

        // Seats come back when the waits end.
        app.executor().advance_clock(DEADLINE);
        app.run_until_parked();
        assert!(waiting.iter().chain(&others).all(|r| r.reply().is_some()));
        let again = start_in(&app, "p", "hal-pending/1 result op-7", Vec::new());
        assert_eq!(again.reply(), None, "waits again");
        WAITERS.with_borrow(|w| assert_eq!(w.values().sum::<usize>(), 1));
    }
}
