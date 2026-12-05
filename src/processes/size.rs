//! Who decides a PTY's size when more than one side shows it: this
//! computer's window and paired computers' handles.
//!
//! Every side states a preference (its rows, columns and cell size). A
//! preference never changes who owns the size: focus or input does
//! ([`SizeArbiter::claim`]), and then the owner's preference is applied
//! before that side's input is written. When the owner goes, the most
//! recently active side left takes over; with none left, the size stays.
//! A terminal no one has claimed yet takes the first preference stated, so
//! a terminal only this computer shows sizes itself as it always did.

use hal_remote_proto::term::{MAX_COLS, MAX_ROWS, MIN_COLS, MIN_ROWS};

use super::term_core::Size;

/// One side that shows a terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    /// This computer's own window.
    Local,
    /// A paired computer's handle.
    Handle(u64),
}

/// A side's preferred size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pref {
    pub size: Size,
    /// Cell size in whole pixels (for text-area size replies).
    pub cell_px: (u16, u16),
    /// Goes up with each preference the side states; older ones are
    /// ignored. The local window, which has no sequence, sends 0.
    pub seq: u64,
}

/// What to apply to the PTY: its size and cell size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Apply {
    pub size: Size,
    pub cell_px: (u16, u16),
}

struct Entry {
    side: Side,
    pref: Pref,
    /// When it was last active (a claim), by the arbiter's clock.
    active: u64,
}

#[derive(Default)]
pub struct SizeArbiter {
    entries: Vec<Entry>,
    owner: Option<Side>,
    /// Goes up with each change of owner.
    generation: u64,
    /// Orders activity.
    clock: u64,
    /// What was applied last.
    applied: Option<Apply>,
}

impl SizeArbiter {
    /// `side`'s preference. Returns what to apply, if it's the owner's (or
    /// the first preference of a terminal no one owns yet) and it changed
    /// the size.
    pub fn prefer(&mut self, side: Side, pref: Pref) -> Option<Apply> {
        // Every side's, this computer's window's too: a paired computer
        // takes at most the protocol's limits.
        let pref = Pref {
            size: Size {
                rows: pref.size.rows.clamp(MIN_ROWS, MAX_ROWS),
                cols: pref.size.cols.clamp(MIN_COLS, MAX_COLS),
            },
            ..pref
        };
        match self.entries.iter_mut().find(|e| e.side == side) {
            Some(entry) => {
                if side != Side::Local && pref.seq < entry.pref.seq {
                    return None;
                }
                entry.pref = pref;
            }
            None => self.entries.push(Entry { side, pref, active: 0 }),
        }
        if self.owner.is_none() {
            self.owner = Some(side);
            self.generation += 1;
        }
        if self.owner == Some(side) { self.apply(pref) } else { None }
    }

    /// `side` is active (focused, or typed): it owns the size from now on.
    /// Returns what to apply, if its preference changes the size.
    pub fn claim(&mut self, side: Side) -> Option<Apply> {
        self.clock += 1;
        let clock = self.clock;
        let entry = self.entries.iter_mut().find(|e| e.side == side);
        let pref = entry.map(|e| {
            e.active = clock;
            e.pref
        });
        if self.owner != Some(side) {
            self.owner = Some(side);
            self.generation += 1;
        }
        self.apply(pref?)
    }

    /// `side` stopped showing the terminal. If it owned the size, the most
    /// recently active side left takes over, its preference applied.
    pub fn release(&mut self, side: Side) -> Option<Apply> {
        self.entries.retain(|e| e.side != side);
        if self.owner != Some(side) {
            return None;
        }
        self.generation += 1;
        let next = self.entries.iter().max_by_key(|e| e.active).map(|e| (e.side, e.pref));
        self.owner = next.map(|(side, _)| side);
        self.apply(next?.1)
    }

    /// The owner and its generation.
    pub fn owner(&self) -> (Option<Side>, u64) {
        (self.owner, self.generation)
    }

    /// The size applied last.
    pub fn applied(&self) -> Option<Apply> {
        self.applied
    }

    fn apply(&mut self, pref: Pref) -> Option<Apply> {
        let apply = Apply { size: pref.size.clamped(), cell_px: pref.cell_px };
        if self.applied == Some(apply) {
            return None;
        }
        self.applied = Some(apply);
        Some(apply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pref(rows: u16, cols: u16, seq: u64) -> Pref {
        Pref { size: Size { rows, cols }, cell_px: (8, 16), seq }
    }

    fn size(apply: Option<Apply>) -> Option<(u16, u16)> {
        apply.map(|a| (a.size.rows, a.size.cols))
    }

    #[test]
    fn a_lone_local_window_sizes_the_terminal_as_before() {
        let mut a = SizeArbiter::default();
        assert_eq!(size(a.prefer(Side::Local, pref(24, 80, 0))), Some((24, 80)));
        assert_eq!(size(a.prefer(Side::Local, pref(30, 100, 0))), Some((30, 100)));
        assert_eq!(a.prefer(Side::Local, pref(30, 100, 0)), None, "unchanged");
        assert_eq!(a.owner().0, Some(Side::Local));
    }

    #[test]
    fn a_preference_never_changes_the_owner() {
        let mut a = SizeArbiter::default();
        a.prefer(Side::Local, pref(24, 80, 0));
        assert_eq!(a.prefer(Side::Handle(1), pref(50, 180, 1)), None);
        assert_eq!(a.owner().0, Some(Side::Local));
        assert_eq!(size(a.prefer(Side::Local, pref(25, 80, 0))), Some((25, 80)));
    }

    #[test]
    fn a_claim_applies_the_claimers_preference() {
        let mut a = SizeArbiter::default();
        a.prefer(Side::Local, pref(24, 80, 0));
        a.prefer(Side::Handle(1), pref(50, 180, 1));
        let (_, before) = a.owner();
        assert_eq!(size(a.claim(Side::Handle(1))), Some((50, 180)));
        assert_eq!(a.owner(), (Some(Side::Handle(1)), before + 1));
        assert_eq!(a.claim(Side::Handle(1)), None, "already applied");
        // The local window's own preference no longer applies...
        assert_eq!(a.prefer(Side::Local, pref(26, 80, 0)), None);
        // ...until it's active again.
        assert_eq!(size(a.claim(Side::Local)), Some((26, 80)));
    }

    #[test]
    fn the_most_recently_active_side_takes_over() {
        let mut a = SizeArbiter::default();
        a.prefer(Side::Local, pref(24, 80, 0));
        a.prefer(Side::Handle(1), pref(40, 100, 1));
        a.prefer(Side::Handle(2), pref(30, 120, 1));
        a.claim(Side::Handle(2));
        a.claim(Side::Local);
        a.claim(Side::Handle(1));
        // Local was active more recently than 2.
        assert_eq!(size(a.release(Side::Handle(1))), Some((24, 80)));
        assert_eq!(a.owner().0, Some(Side::Local));
        assert_eq!(a.release(Side::Handle(2)), None, "not the owner");
        // No one left: the size stays.
        assert_eq!(a.release(Side::Local), None);
        assert_eq!(a.owner().0, None);
        assert_eq!(size(a.applied()), Some((24, 80)));
    }

    #[test]
    fn remote_preferences_are_clamped_and_stale_ones_ignored() {
        let mut a = SizeArbiter::default();
        assert_eq!(size(a.prefer(Side::Handle(1), pref(0, 9999, 5))), Some((1, 500)));
        assert_eq!(size(a.prefer(Side::Handle(1), pref(900, 1, 6))), Some((200, 2)));
        assert_eq!(a.prefer(Side::Handle(1), pref(30, 30, 4)), None, "stale");
        assert_eq!(size(a.applied()), Some((200, 2)));
    }
}
