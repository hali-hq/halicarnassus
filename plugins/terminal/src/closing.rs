//! Closing a terminal from a paired computer (remote terminals, stage 2;
//! `docs/design/desktop-remote-terminals.md`, "On B: one recorded
//! decision").
//!
//! Two kinds of record, kept in the session so a reload, a crash and a
//! restart in place keep them:
//! - **Pins** protect a shell: a computer that showed it in a desktop view
//!   keeps it parked (never ended by the reaper) until it closes it, is
//!   unpaired, or this computer's user ends it. A pin never lets anyone
//!   close it. Device `""` is a pin migrated from stage 1's
//!   `computer_seen`.
//! - **Holds** are the right to close: one per (device, terminal), minted
//!   when that device attaches through this plugin's own pane. Every
//!   decided close spends its hold, whatever the outcome, and records the
//!   outcome, so a resend gets the same answer and a replay is `stale`.
//!
//! `retained` marks a shell a close kept running: it parks whenever it
//! stops being shown, until it ends. Only the host makes these records,
//! through host-only methods (the registry refuses them from `hal call` and
//! other plugins, and [`host_only`] checks the caller too).

use super::*;

/// A device's records at most: its unspent holds (each a reserved decision
/// record) and its decisions of the last [`DECIDED_SECS`].
pub(crate) const RECORDS_PER_DEVICE: usize = 256;
/// And everyone's together.
pub(crate) const RECORDS: usize = 1024;
/// How long a decision is kept for a resend: past a computer's 10 minutes
/// of retries, with margin.
pub(crate) const DECIDED_SECS: u64 = 15 * 60;
/// The device of a pin migrated from stage 1's `computer_seen`: only this
/// computer's user ends its shell.
pub(crate) const MIGRATED: &str = "";

/// The host-only methods: the host calls them with an empty caller.
pub(crate) const PIN: &str = "computer-pin";
pub(crate) const HOLD: &str = "computer-hold";
pub(crate) const CLOSE: &str = "computer-close";
pub(crate) const DEVICES: &str = "computer-devices";
pub(crate) const LOCAL_CLOSED: &str = "local-closed";
/// The host, once this plugin's instance loads (a reload, a restart in
/// place): end the kills decided before it, as this computer's own.
pub(crate) const RESUME_KILLS: &str = "resume-kills";

/// A computer showed `process` in a desktop view.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pin {
    pub process: String,
    pub device: String,
}
persist!(Pin { process, device });

/// `device` may close `process` with generation `gen`; `context` is the
/// mount it attached through (the host's, checked again when it closes).
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Hold {
    pub process: String,
    pub device: String,
    pub generation: u64,
    pub context: String,
}
persist!(Hold { process, device, generation, context });

/// A decided close: what was asked (to tell a resend from a reuse of the
/// id) and the answer, kept [`DECIDED_SECS`] from `at`.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Decided {
    pub device: String,
    pub close: String,
    pub process: String,
    pub generation: u64,
    pub boot: String,
    /// The protocol's words: `closed`, `retained`, `not_offered`.
    pub outcome: String,
    /// With `retained`: `shown`, `held` or `unsure`.
    pub why: String,
    /// Unix seconds.
    pub at: u64,
}
persist!(Decided { device, close, process, generation, boot, outcome, why, at });

/// A kill a close decided, kept until its process is seen to exit (or to be
/// gone), and sent again after a reload. A computer's terminal closed while
/// running keeps its create here too (`close` empty unless a close
/// decided it): still counted, and answered `ended`, until the exit is
/// seen and it's buried.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Kill {
    pub process: String,
    pub close: String,
    pub created: Option<Created>,
}
persist!(Kill { process, close, created });

/// The records a closing change may touch, kept in memory to undo a change
/// the store refused ([`Terminal::commit`]).
pub(crate) struct Snapshot {
    tabs: Vec<Term>,
    active: Option<String>,
    recent: Vec<String>,
    closing: Vec<String>,
    seen: Vec<String>,
    parked: Vec<String>,
    pins: Vec<Pin>,
    holds: Vec<Hold>,
    retained: Vec<String>,
    decided: Vec<Decided>,
    kills: Vec<Kill>,
    next_generation: u64,
    tombstones: Vec<Tombstone>,
    missing: BTreeMap<String, u64>,
    left_here: BTreeMap<String, u64>,
    unshown: Vec<String>,
}

/// Where the session is kept. A write the store refuses (over its limit)
/// leaves the last one there: [`Terminal::commit`] reads it back.
pub(crate) trait Store {
    /// Write `value`; whether it's what the store now holds.
    fn keep(&mut self, value: Option<&str>) -> bool;
}

/// The host's session state, which a crash or reload restores.
pub(crate) struct HostStore;

impl Store for HostStore {
    fn keep(&mut self, value: Option<&str>) -> bool {
        host::state_set(STATE_KEY, value);
        host::state_get(STATE_KEY).as_deref() == value
    }
}

/// What this computer's own close of a terminal came to (`local-closed`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LocalClose {
    /// No computer has records of it: the ordinary reaper's.
    Reaper,
    /// Something still needs it: kept, parked when not shown.
    Parked,
    /// Removed and saved with its kill: the caller kills it (or forgets
    /// it, when it had exited).
    Ended { exited: bool },
}

/// `computer-hold`'s answer when the store refused the hold.
pub(crate) const HOLD_UNSAVED: &str = "unsaved";

/// Why a record change wasn't acknowledged: the store refused the session.
pub(crate) const UNSAVED: &str = "The terminal session couldn't be saved.";

/// What the layout says of a terminal (`has-terminals`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Membership {
    Yes,
    No,
    Unsure,
}

impl Membership {
    /// Anything but `yes` or `no` is `unsure`.
    pub(crate) fn parse(word: &str) -> Self {
        match word {
            "yes" => Membership::Yes,
            "no" => Membership::No,
            _ => Membership::Unsure,
        }
    }
}

/// What the host established about a close before deciding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Facts {
    /// The hold's context still resolves to this plugin's pane, and the
    /// connection may mount it (step 7).
    pub access: bool,
    pub membership: Membership,
    /// A paired device's view (any connection, any device) shows it.
    pub remote_live: bool,
    /// One of those is the closing device's own.
    pub own_live: bool,
}

/// What this computer's window shows of a terminal, for a decision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Here {
    /// In this computer's window, on screen or off.
    pub shown: bool,
    /// It left the window less than a reap round ago.
    pub left: bool,
}

/// A close's decision: the outcome and why (protocol words), and whether
/// its shell ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Decision {
    pub outcome: &'static str,
    pub why: &'static str,
    pub ends: bool,
}

/// What `computer-close check` finds, read-only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Check {
    /// The close was decided already: its answer.
    Stored { outcome: String, why: String },
    /// The id was used for another close.
    Mismatch,
    /// The device's current hold on the terminal (generation, context).
    Hold(u64, String),
    /// It has none.
    NoHold,
}

/// Refuses anyone but the host.
pub(crate) fn host_only(caller: &Caller) -> Result<(), String> {
    if caller.plugin.is_some() || caller.thread.is_some() {
        return Err("Only the host keeps paired computers' terminal records.".into());
    }
    Ok(())
}

impl Terminal {
    /// Stage 1's `computer_seen` becomes migrated pins, once: only for
    /// terminals with no pin (what this build saves there mirrors its pins,
    /// for older builds).
    pub(crate) fn migrate_seen(&mut self) {
        for process in std::mem::take(&mut self.computer_seen) {
            // What this build mirrors there (pinned or retained shells)
            // keeps the records it has; only a stage-1 session's are new.
            if !self.recorded(&process) {
                self.pin(&process, MIGRATED);
            }
        }
    }

    /// Whether `id` is running and something keeps it: a pin or a
    /// `retained` mark. Then it parks when nothing shows it.
    pub(crate) fn protected(&self, id: &str) -> bool {
        let running = self.tabs.iter().any(|t| t.id == id && t.exited.is_none());
        running
            && (self.pins.iter().any(|p| p.process == id) || self.retained.iter().any(|r| r == id))
    }

    /// Whether `id` has any record a close looks at (pins or `retained`).
    fn recorded(&self, id: &str) -> bool {
        self.pins.iter().any(|p| p.process == id) || self.retained.iter().any(|r| r == id)
    }

    /// `computer-pin`: `device` shows `process`. Whether that's new.
    pub(crate) fn pin(&mut self, process: &str, device: &str) -> bool {
        let live = self.tabs.iter().any(|t| t.id == process);
        if !live || self.pins.iter().any(|p| p.process == process && p.device == device) {
            return false;
        }
        self.pins.push(Pin { process: process.to_owned(), device: device.to_owned() });
        true
    }

    fn retain(&mut self, process: &str) {
        if !self.retained.iter().any(|r| r == process) {
            self.retained.push(process.to_owned());
        }
    }

    fn unpin(&mut self, process: &str, device: &str) {
        self.pins.retain(|p| !(p.process == process && p.device == device));
    }

    /// Decisions older than [`DECIDED_SECS`] go.
    pub(crate) fn prune_decided(&mut self, now: u64) {
        self.decided.retain(|d| now.saturating_sub(d.at) < DECIDED_SECS);
    }

    /// `computer-hold`: a new generation for `device` on `process`, or
    /// `None` when the records are full (the attach goes on without one).
    /// One the device holds already is replaced, its reserved record
    /// moving to the new one.
    pub(crate) fn hold(
        &mut self,
        process: &str,
        device: &str,
        context: &str,
        now: u64,
    ) -> Option<u64> {
        if !self.tabs.iter().any(|t| t.id == process) {
            return None;
        }
        self.prune_decided(now);
        self.next_generation += 1;
        let generation = self.next_generation;
        if let Some(hold) =
            self.holds.iter_mut().find(|h| h.process == process && h.device == device)
        {
            // Rotation: the count doesn't change, so no room is needed.
            hold.generation = generation;
            context.clone_into(&mut hold.context);
            return Some(generation);
        }
        let mine = self.holds.iter().filter(|h| h.device == device).count()
            + self.decided.iter().filter(|d| d.device == device).count();
        if mine >= RECORDS_PER_DEVICE || self.holds.len() + self.decided.len() >= RECORDS {
            self.next_generation -= 1;
            return None;
        }
        self.holds.push(Hold {
            process: process.to_owned(),
            device: device.to_owned(),
            generation,
            context: context.to_owned(),
        });
        Some(generation)
    }

    /// `computer-close check`: a decision for (`device`, `close`) already,
    /// or the device's hold on `process`. Changes nothing.
    pub(crate) fn check(
        &self,
        device: &str,
        close: &str,
        process: &str,
        generation: u64,
        boot: &str,
        now: u64,
    ) -> Check {
        let fresh = |d: &&Decided| now.saturating_sub(d.at) < DECIDED_SECS;
        if let Some(d) =
            self.decided.iter().filter(fresh).find(|d| d.device == device && d.close == close)
        {
            if d.process == process && d.generation == generation && d.boot == boot {
                return Check::Stored { outcome: d.outcome.clone(), why: d.why.clone() };
            }
            return Check::Mismatch;
        }
        match self.holds.iter().find(|h| h.device == device && h.process == process) {
            Some(h) => Check::Hold(h.generation, h.context.clone()),
            None => Check::NoHold,
        }
    }

    /// `computer-close status`: the decision for (`device`, `close`).
    pub(crate) fn status(&self, device: &str, close: &str, now: u64) -> Option<(String, String)> {
        self.decided
            .iter()
            .filter(|d| now.saturating_sub(d.at) < DECIDED_SECS)
            .find(|d| d.device == device && d.close == close)
            .map(|d| (d.outcome.clone(), d.why.clone()))
    }

    /// `computer-close decide`, the rules in order, first that applies.
    /// Spends the hold and records the outcome (the caller saves once,
    /// then kills when it [`Decision::ends`]). `None`: the hold isn't the
    /// device's current one (`stale`), and nothing changed.
    #[expect(clippy::too_many_arguments, reason = "the close's fields and what's known of it")]
    pub(crate) fn decide(
        &mut self,
        device: &str,
        close: &str,
        process: &str,
        generation: u64,
        boot: &str,
        facts: Facts,
        here: Here,
        now: u64,
    ) -> Option<Decision> {
        let at = self.holds.iter().position(|h| {
            h.device == device && h.process == process && h.generation == generation
        })?;
        // Spent, whatever comes next.
        self.holds.remove(at);
        self.prune_decided(now);
        let others = self.pins.iter().any(|p| p.process == process && p.device != device)
            || self.parked.iter().any(|p| p == process);
        let decision = if !facts.access {
            Decision { outcome: "not_offered", why: "", ends: false }
        } else if facts.membership == Membership::Unsure || here.left {
            self.retain(process);
            Decision { outcome: "retained", why: "unsure", ends: false }
        } else if facts.membership == Membership::Yes || here.shown || facts.remote_live {
            if !facts.own_live {
                self.unpin(process, device);
            }
            self.retain(process);
            Decision { outcome: "retained", why: "shown", ends: false }
        } else if others {
            self.unpin(process, device);
            self.retain(process);
            Decision { outcome: "retained", why: "held", ends: false }
        } else {
            self.unpin(process, device);
            self.kills.push(Kill {
                process: process.to_owned(),
                close: close.to_owned(),
                created: None,
            });
            Decision { outcome: "closed", why: "", ends: true }
        };
        self.decided.push(Decided {
            device: device.to_owned(),
            close: close.to_owned(),
            process: process.to_owned(),
            generation,
            boot: boot.to_owned(),
            outcome: decision.outcome.to_owned(),
            why: decision.why.to_owned(),
            at: now,
        });
        Some(decision)
    }

    /// `local-closed`: this computer's user closed `process`'s last pane
    /// (the trusted layout said so) and the host settled it. Whether its
    /// shell ends. Only for a terminal with records: one no computer has
    /// shown keeps the ordinary reaper (`None`, nothing changed).
    /// `membership: None`: the settle was cancelled (it came back).
    pub(crate) fn local_closed(
        &mut self,
        process: &str,
        membership: Option<Membership>,
        remote_live: bool,
        here: bool,
    ) -> Option<bool> {
        if !self.recorded(process) || !self.tabs.iter().any(|t| t.id == process) {
            return None;
        }
        let blocked = membership != Some(Membership::No)
            || here
            || remote_live
            || self.pins.iter().any(|p| p.process == process)
            || self.parked.iter().any(|p| p == process);
        if blocked {
            self.retain(process);
            return Some(false);
        }
        Some(true)
    }

    /// `computer-devices`: pins and holds of devices that aren't paired
    /// any more go (never migrated pins). Whether anything did.
    pub(crate) fn keep_devices(&mut self, paired: &[String]) -> bool {
        let before = (self.pins.len(), self.holds.len());
        let paired = |d: &String| d == MIGRATED || paired.contains(d);
        self.pins.retain(|p| paired(&p.device));
        self.holds.retain(|h| paired(&h.device));
        before != (self.pins.len(), self.holds.len())
    }

    /// A terminal ended (closed, forgotten): its pins, holds and
    /// `retained` mark go. Its decisions stay, for resends.
    pub(crate) fn forget_records(&mut self, id: &str) {
        self.pins.retain(|p| p.process != id);
        self.holds.retain(|h| h.process != id);
        self.retained.retain(|r| r != id);
    }

    /// A restart gives the shell a new id: pins move to it, holds don't.
    /// A close for the old id then finds no hold and is answered `stale`
    /// (not recorded), where the design had `not offered`: A shows the same
    /// for both (a design note records it).
    pub(crate) fn move_records(&mut self, old: &str, new: &str) {
        for pin in self.pins.iter_mut().filter(|p| p.process == old) {
            new.clone_into(&mut pin.process);
        }
        if let Some(r) = self.retained.iter_mut().find(|r| *r == old) {
            new.clone_into(r);
        }
        self.holds.retain(|h| h.process != old);
    }

    /// Pending kills after a reload: those still running are killed again;
    /// those exited or gone are done (their creates buried at `now`). The
    /// ids to kill.
    pub(crate) fn resume_kills(&mut self, running: &[String], now: u64) -> Vec<String> {
        let gone: Vec<String> = self
            .kills
            .iter()
            .filter(|k| !running.contains(&k.process))
            .map(|k| k.process.clone())
            .collect();
        for process in gone {
            self.end_kill(&process, now);
        }
        self.kills
            .iter()
            .filter(|k| running.contains(&k.process))
            .map(|k| k.process.clone())
            .collect()
    }

    /// After a load: the pending kills still running are hidden (in
    /// `closing`) until the host resumes them ([`RESUME_KILLS`]); those
    /// exited or gone are done. The ids still to kill.
    pub(crate) fn park_kills(&mut self, running: &[String], now: u64) -> Vec<String> {
        let parked = self.resume_kills(running, now);
        for id in &parked {
            if !self.closing.contains(id) {
                self.closing.push(id.clone());
            }
        }
        parked
    }

    /// Running terminal `process`, a computer's create, was removed: its
    /// create stays in a pending kill (the one a close decided, if any)
    /// until its exit is seen.
    pub(crate) fn reserve_kill(&mut self, process: &str, created: Created) {
        match self.kills.iter_mut().find(|k| k.process == process) {
            Some(kill) => kill.created = Some(created),
            None => self.kills.push(Kill {
                process: process.to_owned(),
                close: String::new(),
                created: Some(created),
            }),
        }
    }

    /// `process`'s exit was seen (or it's gone): its pending kill is done,
    /// and the create it kept is buried at `now`.
    pub(crate) fn end_kill(&mut self, process: &str, now: u64) {
        let Some(at) = self.kills.iter().position(|k| k.process == process) else { return };
        if let Some(created) = self.kills.remove(at).created {
            self.bury(&created, now);
        }
    }

    /// What a closing record change may touch, as it is in memory now
    /// (exited terminals included, which the saved session leaves out).
    pub(crate) fn snapshot(&self) -> Snapshot {
        Snapshot {
            tabs: self.tabs.clone(),
            active: self.active.clone(),
            recent: self.recent.clone(),
            closing: self.closing.clone(),
            seen: self.seen.clone(),
            parked: self.parked.clone(),
            pins: self.pins.clone(),
            holds: self.holds.clone(),
            retained: self.retained.clone(),
            decided: self.decided.clone(),
            kills: self.kills.clone(),
            next_generation: self.next_generation,
            tombstones: self.tombstones.clone(),
            missing: self.missing.clone(),
            left_here: self.left_here.clone(),
            unshown: self.unshown.clone(),
        }
    }

    fn roll_back(&mut self, to: Snapshot) {
        self.tabs = to.tabs;
        self.active = to.active;
        self.recent = to.recent;
        self.closing = to.closing;
        self.seen = to.seen;
        self.parked = to.parked;
        self.pins = to.pins;
        self.holds = to.holds;
        self.retained = to.retained;
        self.decided = to.decided;
        self.kills = to.kills;
        self.next_generation = to.next_generation;
        self.tombstones = to.tombstones;
        self.missing = to.missing;
        self.left_here = to.left_here;
        self.unshown = to.unshown;
    }

    /// Save the session to `store` and check it was kept. If it wasn't,
    /// everything goes back to `before`, as it was in memory before the
    /// change, so nothing is acknowledged, shown as protected or killed on
    /// the strength of it.
    pub(crate) fn commit(&mut self, before: Snapshot, store: &mut impl Store) -> bool {
        if store.keep(Some(&self.session())) {
            return true;
        }
        self.roll_back(before);
        false
    }

    /// `park-released <reference>…`, saved: the layout let go of these
    /// terminals because a thread's archive closed their history, not
    /// because the user closed them. Each running one that isn't on this
    /// computer's screen is parked, listed as not open anywhere, rather than
    /// left to the reaper. Returns the references the layout may now let go
    /// of: those that need no park (ended, gone, another computer's) and
    /// those whose park the store has, checked even when it was parked
    /// already. One on screen stays released: a frame can still drop its
    /// view, and only a stored park, or the layout holding it again, ends
    /// that. A refused save rolls back and acknowledges no park.
    pub(crate) fn park_released_saved(
        &mut self,
        references: &[String],
        here: &[String],
        store: &mut impl Store,
    ) -> Vec<String> {
        let before = self.snapshot();
        let mut free: Vec<&String> = Vec::new();
        let mut parking: Vec<&String> = Vec::new();
        for reference in references {
            let id = terminal_ids(std::slice::from_ref(reference)).pop();
            let running = |id: &String| self.tabs.iter().any(|t| &t.id == id && t.exited.is_none());
            match id {
                Some(id) if running(&id) => {
                    if here.contains(&id) {
                        continue;
                    }
                    if !self.parked.contains(&id) {
                        self.parked.push(id);
                    }
                    parking.push(reference);
                }
                _ => free.push(reference),
            }
        }
        let stored = !parking.is_empty() && self.commit(before, store);
        references
            .iter()
            .filter(|r| free.contains(r) || (stored && parking.contains(r)))
            .cloned()
            .collect()
    }

    /// `computer-pin`, saved: `pinned` (the store has it), `missing` (no
    /// such terminal), or `unsaved` (a new pin rolled back; the host doesn't
    /// show the terminal and asks again).
    pub(crate) fn pin_saved(
        &mut self,
        process: &str,
        device: &str,
        store: &mut impl Store,
    ) -> &'static str {
        if !self.tabs.iter().any(|t| t.id == process) {
            return "missing";
        }
        // Saved and checked even when the pin is there already: a create or
        // a restart adds or moves pins with an unchecked save.
        let before = self.snapshot();
        self.pin(process, device);
        if self.commit(before, store) { "pinned" } else { "unsaved" }
    }

    /// `computer-hold`, saved: a generation only once the store has it;
    /// `Ok(None)` with no room (or no such terminal), `Err` when the store
    /// refused it (rolled back: an older hold the device has stays its
    /// current one, so the host refuses the attach).
    pub(crate) fn hold_saved(
        &mut self,
        process: &str,
        device: &str,
        context: &str,
        now: u64,
        store: &mut impl Store,
    ) -> Result<Option<u64>, &'static str> {
        let before = self.snapshot();
        let Some(generation) = self.hold(process, device, context, now) else { return Ok(None) };
        if self.commit(before, store) { Ok(Some(generation)) } else { Err(HOLD_UNSAVED) }
    }

    /// `local-closed`, saved (the kill journalled with the removal). An
    /// error: the store refused, and nothing changed.
    pub(crate) fn local_close_saved(
        &mut self,
        process: &str,
        membership: Option<Membership>,
        remote_live: bool,
        here: bool,
        now: u64,
        store: &mut impl Store,
    ) -> Result<LocalClose, String> {
        let before = self.snapshot();
        match self.local_closed(process, membership, remote_live, here) {
            Some(true) => {
                self.journal_kill(process);
                let exited = self.remove_terminal(process, now).unwrap_or(true);
                if !self.commit(before, store) {
                    return Err(UNSAVED.into());
                }
                Ok(LocalClose::Ended { exited })
            }
            Some(false) => Ok(LocalClose::Parked),
            None => Ok(LocalClose::Reaper),
        }
    }

    /// A running terminal this computer's close ends: its kill is kept
    /// (with the save that removes it) until its exit is seen, so a crash
    /// before the kill sends it again after the reload.
    fn journal_kill(&mut self, process: &str) {
        let running = self.tabs.iter().any(|t| t.id == process && t.exited.is_none());
        if running && !self.kills.iter().any(|k| k.process == process) {
            self.kills.push(Kill {
                process: process.to_owned(),
                close: String::new(),
                created: None,
            });
        }
    }

    /// `computer-close decide`, saved: the decision, and for one that ends
    /// the shell, whether it had exited already (`Some(false)`: kill it
    /// now, `Some(true)`: forget it). `Ok(None)`: stale. An error: the
    /// store refused, and nothing changed.
    #[expect(clippy::too_many_arguments, reason = "the close's fields and what's known of it")]
    pub(crate) fn decide_saved(
        &mut self,
        device: &str,
        close: &str,
        process: &str,
        generation: u64,
        boot: &str,
        facts: Facts,
        here: Here,
        now: u64,
        store: &mut impl Store,
    ) -> Result<Option<(Decision, Option<bool>)>, String> {
        let before = self.snapshot();
        let Some(decision) =
            self.decide(device, close, process, generation, boot, facts, here, now)
        else {
            return Ok(None);
        };
        let ended = if decision.ends {
            let ended = self.remove_terminal(process, now);
            if ended != Some(false) {
                // Nothing left to kill.
                self.end_kill(process, now);
            }
            ended
        } else {
            None
        };
        if !self.commit(before, store) {
            return Err(UNSAVED.into());
        }
        Ok(Some((decision, ended)))
    }

    /// The host-only methods' dispatch.
    pub(crate) fn call_closing(
        &mut self,
        method: &str,
        args: &[String],
        caller: &Caller,
    ) -> Result<String, String> {
        host_only(caller)?;
        self.attach();
        let now = host::now();
        match (method, args) {
            (PIN, [device, process]) => {
                let pinned = self.pin_saved(process, device, &mut HostStore);
                if pinned != "missing" {
                    self.track_shown();
                }
                Ok(pinned.into())
            }
            (HOLD, [device, process, context]) => {
                Ok(match self.hold_saved(process, device, context, now, &mut HostStore) {
                    Ok(held) => held.map(|g| g.to_string()).unwrap_or_default(),
                    Err(word) => word.into(),
                })
            }
            (CLOSE, [verb, rest @ ..]) => self.close_verb(verb, rest, now),
            (DEVICES, paired) => {
                if self.keep_devices(paired) {
                    self.save_session();
                    // Shells only those devices kept may end now.
                    self.track_shown();
                }
                Ok(String::new())
            }
            (RESUME_KILLS, []) => {
                let running: Vec<String> = host::processes()
                    .into_iter()
                    .filter(|p| p.pty && p.running)
                    .map(|p| p.id)
                    .collect();
                for id in self.park_kills(&running, now) {
                    host::process_kill(&id, None);
                }
                Ok(String::new())
            }
            (LOCAL_CLOSED, [process, verdict, remote_live]) => {
                let membership = (verdict != "cancel").then(|| Membership::parse(verdict));
                let here = Shown::read().here.contains(process);
                let live = remote_live == "1";
                let ends =
                    self.local_close_saved(process, membership, live, here, now, &mut HostStore)?;
                match ends {
                    LocalClose::Ended { exited } => {
                        if exited {
                            host::process_forget(process);
                        } else {
                            host::process_kill(process, None);
                        }
                        Ok("closed".into())
                    }
                    LocalClose::Parked => {
                        self.save_session();
                        Ok("parked".into())
                    }
                    LocalClose::Reaper => Ok("local".into()),
                }
            }
            _ => Err(format!("{method}: unexpected arguments.")),
        }
    }

    fn close_verb(&mut self, verb: &str, args: &[String], now: u64) -> Result<String, String> {
        let number =
            |s: &str| s.parse::<u64>().map_err(|err| format!("A generation is a number: {err}"));
        match (verb, args) {
            ("check", [device, close, process, generation, boot]) => {
                Ok(match self.check(device, close, process, number(generation)?, boot, now) {
                    Check::Stored { outcome, why } => format!("stored {outcome} {why}"),
                    Check::Mismatch => "mismatch".into(),
                    Check::Hold(generation, context) => format!("hold {generation}\n{context}"),
                    Check::NoHold => "none".into(),
                })
            }
            ("status", [device, close]) => Ok(match self.status(device, close, now) {
                Some((outcome, why)) => format!("stored {outcome} {why}"),
                None => "unknown".into(),
            }),
            (
                "decide",
                [device, close, process, generation, boot, access, membership, remote, own],
            ) => {
                let facts = Facts {
                    access: access == "ok",
                    membership: Membership::parse(membership),
                    remote_live: remote == "1",
                    own_live: own == "1",
                };
                let here = Here {
                    shown: Shown::read().here.contains(process),
                    left: self.left_here.contains_key(process.as_str()),
                };
                let generation = number(generation)?;
                let decided = self.decide_saved(
                    device,
                    close,
                    process,
                    generation,
                    boot,
                    facts,
                    here,
                    now,
                    &mut HostStore,
                )?;
                let Some((decision, ended)) = decided else { return Ok("stale".into()) };
                // Recorded (with its kill) before the kill is asked for.
                match ended {
                    Some(false) => host::process_kill(process, None),
                    Some(true) => host::process_forget(process),
                    None => {}
                }
                self.track_shown();
                Ok(format!("{} {}", decision.outcome, decision.why))
            }
            _ => Err(format!("computer-close {verb}: unexpected arguments.")),
        }
    }
}

#[cfg(test)]
#[path = "closing_tests.rs"]
mod tests;
