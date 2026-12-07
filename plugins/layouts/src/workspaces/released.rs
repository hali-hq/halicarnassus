//! Terminals a thread's removal let go of, until hal.terminal has parked
//! them.
//!
//! Archiving or deleting a thread closes its tabs and panes, Back and
//! Forward included (`close_thread`, `blank_offscreen`, the render-time
//! prune in `fix_threads`). A terminal only that history kept would leave
//! the kept list, and hal.terminal's reaper would end its shell, though the
//! user never closed it. So what such a removal drops stays in the
//! published kept list ([`Workspaces::published_kept`]) until hal.terminal
//! says it parked it (`park-released`, answered by `parked-released`): a
//! parked shell runs on, listed as not open anywhere. A user's own close
//! adds nothing here; that's how the user lets a terminal go.
//!
//! A missing, refused or lost answer only keeps the references published,
//! which keeps their shells running. Nothing here holds back what the
//! layout adds: the kept list is always what the panes keep, plus these.

use hal_sdk::host;

use super::Workspaces;
use crate::membership;

/// Why an event may ask again for a list asked already
/// ([`Workspaces::ask_to_park`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Again {
    No,
    /// The user's own input on this computer.
    Local,
    /// Plugins changed: hal.terminal may be a new instance.
    Reload,
}

/// The most references one `park-released` names, and the size past which
/// the list logs (once) that it has grown: nothing past it is dropped, as
/// dropping one could end its shell.
pub const MAX_RELEASED: usize = 256;

/// hal.terminal's method that parks what [`Workspaces::released`] holds.
const PARK_RELEASED: &str = "park-released";
/// The method hal.terminal answers with, on the layout.
pub const PARKED_RELEASED: &str = "parked-released";

impl Workspaces {
    /// Every terminal reference any workspace holds, in tabs and in Back
    /// and Forward, sorted and deduplicated: what [`Self::release_dropped`]
    /// compares against.
    pub fn held_terminals(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for ws in &self.list {
            ws.tiling.visit_references(&mut |reference| {
                if membership::is_terminal(reference) {
                    out.push(reference.to_owned());
                }
                true
            });
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// A thread's removal ran since `before` ([`Self::held_terminals`]):
    /// what it dropped is released, until hal.terminal parks it. Logs,
    /// once, when that grows past [`MAX_RELEASED`].
    pub fn release_dropped(&mut self, before: &[String]) {
        if let Some(waiting) = self.note_dropped(before) {
            host::log(&format!(
                "{waiting} terminals wait for hal.terminal to park them; all stay kept until it does"
            ));
        }
    }

    /// [`Self::release_dropped`] without the host: how many wait, the
    /// first time they're past [`MAX_RELEASED`].
    fn note_dropped(&mut self, before: &[String]) -> Option<usize> {
        if before.is_empty() {
            return None;
        }
        let after = self.held_terminals();
        for reference in before {
            if after.binary_search(reference).is_err()
                && let Err(at) = self.released.binary_search(reference)
            {
                self.released.insert(at, reference.clone());
            }
        }
        let over = self.released.len() > MAX_RELEASED && !self.released_overflow_logged;
        self.released_overflow_logged |= over;
        over.then_some(self.released.len())
    }

    /// The render-time repair closed hidden tabs that held `dropped`
    /// (`Tiling::fix_threads`): the terminals among them no workspace holds
    /// any more are released. Walks the workspaces only when one was.
    pub fn release(&mut self, dropped: &[String]) {
        let terminals: Vec<String> =
            dropped.iter().filter(|r| membership::is_terminal(r)).cloned().collect();
        if terminals.is_empty() {
            return;
        }
        let mut before = terminals;
        before.sort_unstable();
        before.dedup();
        self.release_dropped(&before);
    }

    /// What's released that a workspace holds again (shown, or in Back or
    /// Forward) is the layout's once more: its own membership takes over,
    /// and the user's close of it is theirs. Walks only while some wait.
    pub fn supersede_held(&mut self) {
        if self.released.is_empty() {
            return;
        }
        let held = self.held_terminals();
        self.released.retain(|r| held.binary_search(r).is_err());
    }

    /// hal.terminal parked `references` (`parked-released`): they leave
    /// the kept list. Returns whether any was waiting.
    pub fn parked_released(&mut self, references: &[String]) -> bool {
        let before = self.released.len();
        self.released.retain(|r| !references.contains(r));
        if self.released.len() <= MAX_RELEASED {
            self.released_overflow_logged = false;
        }
        self.released.len() != before
    }

    /// What the kept list publishes: what every workspace's pane history
    /// keeps, and what's released, sorted and deduplicated.
    pub fn published_kept(&self) -> Vec<String> {
        let mut refs: Vec<String> =
            self.list.iter().flat_map(|ws| ws.tiling.kept_references()).collect();
        refs.extend(self.released.iter().cloned());
        refs.sort_unstable();
        refs.dedup();
        refs
    }

    /// Ask hal.terminal to park what's released, if anything is and it
    /// wasn't asked already (see [`Self::to_ask`]). From host events only,
    /// never from render: what a render released waits for the next event.
    pub fn ask_to_park(&mut self, again: Again) {
        if let Some(first) = self.next_ask(again) {
            host::call_plugin(crate::TERMINAL_PLUGIN, PARK_RELEASED, &first);
        }
    }

    /// [`Self::ask_to_park`] without the host: what to ask now. A list it
    /// asked already isn't asked again, so a terminal that never answers
    /// (one that doesn't know the method) gets no call per event, unless:
    /// - the list changed (a new release, or an answer for part of it);
    /// - hal.terminal may have reloaded ([`Again::Reload`]): always;
    /// - the user did something on this computer ([`Again::Local`]): once
    ///   per list. An answer to an ask made for a remote archive is refused
    ///   by the host's layout-call gate; this ask, from the user's own
    ///   input, is this computer's, and its answer passes.
    fn next_ask(&mut self, again: Again) -> Option<Vec<String>> {
        if self.released.is_empty() {
            self.asked = None;
            return None;
        }
        let first = self.released[..self.released.len().min(MAX_RELEASED)].to_vec();
        let ask = match &self.asked {
            Some((asked, retried)) if *asked == first => match again {
                Again::Reload => true,
                Again::Local => !retried,
                Again::No => false,
            },
            _ => true,
        };
        if !ask {
            return None;
        }
        let retried =
            matches!(&self.asked, Some((asked, _)) if *asked == first) && again == Again::Local;
        self.asked = Some((first.clone(), retried));
        Some(first)
    }

    /// What's released, for `has-terminals`: still the layout's.
    pub fn released(&self) -> &[String] {
        &self.released
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tiling::Tiling;
    use hal_sdk::json::{Persist, Value};

    fn released(refs: &[&str]) -> Workspaces {
        let mut ws = Workspaces::from_tiling(Tiling::default());
        let refs: Vec<String> = refs.iter().map(|r| (*r).to_owned()).collect();
        ws.note_dropped(&refs);
        ws
    }

    /// The handshake: an ask, an answer the host refused (a remote
    /// archive's), no ask again on the next ordinary events, one more on
    /// the user's own input, whose answer passes; a reload always asks.
    #[test]
    fn an_unanswered_ask_is_asked_again_only_when_it_may_be_answered() {
        let mut ws = released(&["terminal:t1"]);
        let t1 = vec!["terminal:t1".to_owned()];
        assert_eq!(ws.next_ask(Again::No), Some(t1.clone()));
        // The answer never came (refused under Remote, or a terminal that
        // doesn't know the method): ordinary events and publishes don't ask.
        assert_eq!(ws.next_ask(Again::No), None);
        assert_eq!(ws.next_ask(Again::No), None);
        // The user's own input on this computer: once.
        assert_eq!(ws.next_ask(Again::Local), Some(t1.clone()));
        assert_eq!(ws.next_ask(Again::Local), None, "once per list");
        // hal.terminal may have reloaded.
        assert_eq!(ws.next_ask(Again::Reload), Some(t1));
        // A new release changes the list: asked at once.
        ws.note_dropped(&["terminal:t2".to_owned()]);
        assert_eq!(ws.next_ask(Again::No), Some(vec!["terminal:t1".into(), "terminal:t2".into()]));
        // The answer for both: nothing left, nothing asked.
        assert!(ws.parked_released(&["terminal:t1".into(), "terminal:t2".into()]));
        assert_eq!(ws.next_ask(Again::Local), None);
        assert_eq!(ws.published_kept(), Vec::<String>::new());
    }

    /// A hand-edited (or older) file: duplicates go, and so does what
    /// isn't a terminal.
    #[test]
    fn a_saved_list_is_deduplicated_and_holds_only_terminals() {
        let saved = Value::parse(
            r#"{"active":0,"list":[{"id":0,"tiling":null}],"released":["terminal:t2","file:/a","terminal:t1","terminal:t2","remote:0123456789abcdef:terminal:x",7]}"#,
        )
        .unwrap();
        let ws = Workspaces::from_json(&saved).unwrap();
        assert_eq!(
            ws.released(),
            ["remote:0123456789abcdef:terminal:x", "terminal:t1", "terminal:t2"]
        );
    }

    /// Past the cap nothing is dropped: every reference stays published,
    /// and it's said once, until the list fits again.
    #[test]
    fn past_the_cap_everything_stays_kept_and_it_says_so_once() {
        let mut ws = Workspaces::from_tiling(Tiling::default());
        let many: Vec<String> = (0..MAX_RELEASED + 10).map(|n| format!("terminal:t{n}")).collect();
        assert_eq!(ws.note_dropped(&many), Some(MAX_RELEASED + 10));
        assert_eq!(ws.published_kept().len(), MAX_RELEASED + 10);
        let more = vec!["terminal:extra".to_owned()];
        assert_eq!(ws.note_dropped(&more), None, "said once");
        assert_eq!(ws.published_kept().len(), MAX_RELEASED + 11);
        assert!(ws.parked_released(&many[..20]));
        assert!(!ws.released_overflow_logged, "it fits again");
    }
}
