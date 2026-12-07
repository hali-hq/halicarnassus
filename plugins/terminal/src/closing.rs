//! Closing a terminal from a paired computer (remote terminals, stage 2;
//! `docs/design/desktop-remote-terminals.md`, "Stage 2: closing").
//!
//! Records kept in the session, so a reload, a crash and a restart in
//! place keep them:
//! - **Pins:** a computer that showed a terminal in a desktop view keeps it
//!   parked (never ended by the reaper) until it closes it, is unpaired, or
//!   this computer's user ends it. Device `""` is a pin migrated from stage
//!   1's `computer_seen`.
//! - **`retained`** marks a shell a close kept running: it parks whenever
//!   it stops being shown, until it ends.
//! - **Kills** a close decided, until the process is seen to end, so one
//!   cut short by a reload is sent again.
//!
//! The host calls the methods here: `computer-pin`, `computer-close`,
//! `computer-devices` and `local-closed`.

use super::*;

/// The device of a pin migrated from stage 1's `computer_seen`: only this
/// computer's user ends its shell.
pub(crate) const MIGRATED: &str = "";

pub(crate) const PIN: &str = "computer-pin";
pub(crate) const CLOSE: &str = "computer-close";
pub(crate) const DEVICES: &str = "computer-devices";
pub(crate) const LOCAL_CLOSED: &str = "local-closed";

/// A computer showed `process` in a desktop view.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pin {
    pub process: String,
    pub device: String,
}
persist!(Pin { process, device });

/// A kill a close decided, kept until its process is seen to exit (or to be
/// gone), and sent again after a reload. A computer's terminal closed while
/// running keeps its create here too: still counted, and answered `ended`,
/// until the exit is seen and it's buried.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Kill {
    pub process: String,
    pub created: Option<Created>,
}
persist!(Kill { process, created });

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

/// What else shows a terminal when a close is decided.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Showing {
    /// The layout has it (or can't say otherwise): anything but `no`.
    pub layout: bool,
    /// A paired device's view shows it (not the closing one's).
    pub remote: bool,
    /// This computer's window shows it, on screen or off, or it left the
    /// window less than a reap round ago.
    pub here: bool,
}

impl Terminal {
    /// Stage 1's `computer_seen` becomes migrated pins, once: only for
    /// terminals with no pin (what this build saves there mirrors its pins,
    /// for older builds).
    pub(crate) fn migrate_seen(&mut self) {
        for process in std::mem::take(&mut self.computer_seen) {
            if !self.recorded(&process) {
                self.pin(&process, MIGRATED);
            }
        }
    }

    /// Whether `id` is running and something keeps it: a pin or a
    /// `retained` mark. Then it parks when nothing shows it.
    pub(crate) fn protected(&self, id: &str) -> bool {
        let running = self.tabs.iter().any(|t| t.id == id && t.exited.is_none());
        running && self.recorded(id)
    }

    /// Whether `id` has a pin or a `retained` mark.
    fn recorded(&self, id: &str) -> bool {
        self.pins.iter().any(|p| p.process == id) || self.retained.iter().any(|r| r == id)
    }

    /// `computer-pin`: `device` shows `process`. Whether that's new (never
    /// for a terminal that isn't here).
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

    /// Whether something still keeps `process`: `showing` shows it,
    /// another device pins it, or this computer's user parked it. Then it
    /// gets a `retained` mark, so it parks when it stops being shown.
    fn keeps(&mut self, process: &str, showing: Showing) -> bool {
        let others = self.pins.iter().any(|p| p.process == process)
            || self.parked.iter().any(|p| p == process);
        let keeps = showing.layout || showing.remote || showing.here || others;
        if keeps {
            self.retain(process);
        }
        keeps
    }

    /// `computer-close`: `device` closed its last view of `process`, so its
    /// pin goes. Whether the shell ends ([`Self::keeps`]).
    pub(crate) fn close_for(&mut self, device: &str, process: &str, showing: Showing) -> bool {
        self.pins.retain(|p| !(p.process == process && p.device == device));
        !self.keeps(process, showing)
    }

    /// `local-closed`: this computer's user closed `process`'s last pane
    /// and it settled. Whether its shell ends ([`Self::keeps`]); `None` for
    /// a terminal no computer has records of, which keeps the ordinary
    /// reaper. A `retained` mark doesn't keep it: it's only there to stop
    /// passive losses.
    pub(crate) fn local_closed(&mut self, process: &str, showing: Showing) -> Option<bool> {
        if !self.recorded(process) || !self.tabs.iter().any(|t| t.id == process) {
            return None;
        }
        Some(!self.keeps(process, showing))
    }

    /// `computer-devices`: pins of devices that aren't paired any more go
    /// (never migrated pins). Whether any did.
    pub(crate) fn keep_devices(&mut self, paired: &[String]) -> bool {
        let before = self.pins.len();
        self.pins.retain(|p| p.device == MIGRATED || paired.contains(&p.device));
        before != self.pins.len()
    }

    /// A terminal ended (closed, forgotten): its pins and `retained` mark
    /// go.
    pub(crate) fn forget_records(&mut self, id: &str) {
        self.pins.retain(|p| p.process != id);
        self.retained.retain(|r| r != id);
    }

    /// A restart gives the shell a new id: its records move to it.
    pub(crate) fn move_records(&mut self, old: &str, new: &str) {
        for pin in self.pins.iter_mut().filter(|p| p.process == old) {
            new.clone_into(&mut pin.process);
        }
        if let Some(r) = self.retained.iter_mut().find(|r| *r == old) {
            new.clone_into(r);
        }
    }

    /// Pending kills after a load: those exited or gone are done (their
    /// creates buried at `now`); those still running are hidden (in
    /// `closing`). The ids still to kill.
    pub(crate) fn park_kills(&mut self, running: &[String], now: u64) -> Vec<String> {
        let gone: Vec<String> = (self.kills.iter())
            .filter(|k| !running.contains(&k.process))
            .map(|k| k.process.clone())
            .collect();
        for process in gone {
            self.end_kill(&process, now);
        }
        let parked: Vec<String> = self.kills.iter().map(|k| k.process.clone()).collect();
        for id in &parked {
            if !self.closing.contains(id) {
                self.closing.push(id.clone());
            }
        }
        parked
    }

    /// Running terminal `process`, a computer's create, was removed: its
    /// create stays in a pending kill until its exit is seen.
    pub(crate) fn reserve_kill(&mut self, process: &str, created: Created) {
        match self.kills.iter_mut().find(|k| k.process == process) {
            Some(kill) => kill.created = Some(created),
            None => self.kills.push(Kill { process: process.to_owned(), created: Some(created) }),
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

    /// End running terminal `process`: removed, with its kill kept (and
    /// saved) until its exit is seen, so a reload before then sends it
    /// again; one that had exited is forgotten.
    fn end_terminal(&mut self, process: &str, now: u64) {
        let running = self.tabs.iter().any(|t| t.id == process && t.exited.is_none());
        if running && !self.kills.iter().any(|k| k.process == process) {
            self.kills.push(Kill { process: process.to_owned(), created: None });
        }
        let exited = self.remove_terminal(process, now).unwrap_or(true);
        if exited {
            self.end_kill(process, now);
        }
        self.save_session();
        if exited {
            host::process_forget(process);
        } else {
            host::process_kill(process, None);
        }
    }

    /// `park-released <reference>…`: the layout let go of these terminals
    /// because a thread's archive closed their history, not because the
    /// user closed them. Each running one that isn't on this computer's
    /// screen is parked, listed as not open anywhere, rather than left to
    /// the reaper. Returns the references the layout may now let go of:
    /// all but those on screen, which stay released (a frame can still drop
    /// their view, and only a park, or the layout holding them again, ends
    /// that).
    pub(crate) fn park_released(&mut self, references: &[String], here: &[String]) -> Vec<String> {
        let mut free = Vec::new();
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
                }
                _ => {}
            }
            free.push(reference.clone());
        }
        free
    }

    /// The methods the host calls for paired computers' terminals.
    pub(crate) fn call_closing(&mut self, method: &str, args: &[String]) -> Result<String, String> {
        self.attach();
        let now = host::now();
        match (method, args) {
            (PIN, [device, process]) => {
                if self.pin(process, device) {
                    self.save_session();
                    self.track_shown();
                } else if !self.tabs.iter().any(|t| &t.id == process) {
                    return Ok("missing".into());
                }
                Ok("pinned".into())
            }
            (CLOSE, [device, process, membership, remote]) => {
                let showing = self.showing(process, membership, remote);
                let running = self.tabs.iter().any(|t| &t.id == process && t.exited.is_none());
                if !running {
                    // Gone or exited already: nothing keeps it.
                    if self.tabs.iter().any(|t| &t.id == process) {
                        self.end_terminal(process, now);
                    }
                    return Ok("closed".into());
                }
                let ends = self.close_for(device, process, showing);
                if ends {
                    self.end_terminal(process, now);
                } else {
                    self.save_session();
                }
                self.track_shown();
                Ok(if ends { "closed" } else { "kept" }.into())
            }
            (DEVICES, paired) => {
                if self.keep_devices(paired) {
                    self.save_session();
                    // Shells only those devices kept may end now.
                    self.track_shown();
                }
                Ok(String::new())
            }
            (LOCAL_CLOSED, [process, membership, remote]) => {
                let showing = self.showing(process, membership, remote);
                Ok(match self.local_closed(process, showing) {
                    Some(true) => {
                        self.end_terminal(process, now);
                        "closed"
                    }
                    Some(false) => {
                        self.save_session();
                        "parked"
                    }
                    None => "local",
                }
                .into())
            }
            _ => Err(format!("{method}: unexpected arguments.")),
        }
    }

    /// What shows `process` besides the view that closed it: the layout's
    /// answer, whether another device's view does (`"1"`), and this
    /// computer's window.
    fn showing(&self, process: &str, membership: &str, remote: &str) -> Showing {
        let id = process.to_owned();
        Showing {
            layout: Membership::parse(membership) != Membership::No,
            remote: remote == "1",
            here: Shown::read().here.contains(&id) || self.left_here.contains_key(process),
        }
    }
}

#[cfg(test)]
#[path = "closing_tests.rs"]
mod tests;
