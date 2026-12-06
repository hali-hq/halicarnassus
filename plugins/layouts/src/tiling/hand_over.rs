//! The tree side of `hand-over` (`docs/design/remote-workspaces.md`,
//! section 2): a pane's tab that showed this device's panel shows another
//! computer's in its place, as if it always had.

use super::{Pane, Tiling};

impl Pane {
    /// Put `new` in the place of the tab showing `old` (in front or
    /// hidden), without switching tabs and without leaving `old` to go back
    /// or forward to: ⌘[ there would only hand over again. A name the user
    /// gave the tab follows it. Returns whether a tab showed `old`.
    fn swap_tab_reference(&mut self, old: &str, new: &str) -> bool {
        if old == new {
            return false;
        }
        let (show, back, forward, name) = if self.show == old {
            (&mut self.show, &mut self.back, &mut self.forward, &mut self.name)
        } else if let Some(tab) = self.tabs.iter_mut().find(|t| t.show == old) {
            (&mut tab.show, &mut tab.back, &mut tab.forward, &mut tab.name)
        } else {
            return false;
        };
        new.clone_into(show);
        back.retain(|r| r != old && r != new);
        forward.retain(|r| r != old && r != new);
        if let Some(name) = name.as_mut().filter(|n| n.of == old) {
            new.clone_into(&mut name.of);
        }
        true
    }
}

impl Tiling {
    /// `pane`'s tab showing `old` shows `new` instead, in place: no focus
    /// change, no reveal, no history ([`Pane::swap_tab_reference`]).
    /// Returns whether it did; nothing if the pane is gone or moved on.
    pub fn hand_over_in_pane(&mut self, pane: u32, old: &str, new: &str) -> bool {
        self.root.pane_mut(pane).is_some_and(|p| p.swap_tab_reference(old, new))
    }
}

#[cfg(test)]
mod tests {
    use super::super::How;
    use super::*;

    const FILES: &str = "panel:hal.files/files";
    const THEIRS: &str = "remote:b1:panel:hal.files/files#ctx={}";

    #[test]
    fn the_swap_leaves_nothing_to_go_back_to() {
        let mut p = Pane::new(3, "thread:a");
        p.navigate(FILES);
        p.navigate("thread:b");
        // Back to Files: thread:b is ahead, thread:a and nothing else behind.
        assert!(p.step(false, |_| true));
        assert_eq!(p.show, FILES);
        assert!(p.swap_tab_reference(FILES, THEIRS));
        assert_eq!(p.show, THEIRS);
        assert_eq!(p.back, ["thread:a"]);
        assert_eq!(p.forward, ["thread:b"]);
        // ⌘[ goes to thread:a; ⌘] comes back to theirs, never to this
        // device's Files.
        assert!(p.step(false, |_| true));
        assert_eq!(p.show, "thread:a");
        assert!(p.step(true, |_| true));
        assert_eq!(p.show, THEIRS);
        assert!(!p.history_shows().any(|r| r == FILES));
    }

    #[test]
    fn a_hidden_tab_swaps_without_coming_to_the_front() {
        let mut p = Pane::new(3, FILES);
        p.add_tab("thread:a");
        let at = p.current_tab();
        assert_eq!(p.show, "thread:a");
        assert!(p.swap_tab_reference(FILES, THEIRS));
        assert_eq!(p.current_tab(), at);
        assert_eq!(p.show, "thread:a");
        assert!(p.tab_shows().contains(&THEIRS) && !p.tab_shows().contains(&FILES));
    }

    #[test]
    fn a_pane_that_moved_on_is_left_alone() {
        let mut t = Tiling::default();
        let pane = t.put(FILES, How::Auto, None).expect("placed");
        let focused = t.focused;
        t.root.pane_mut(pane).expect("pane").navigate("thread:a");
        assert!(!t.hand_over_in_pane(pane, FILES, THEIRS));
        assert!(!t.hand_over_in_pane(pane + 100, FILES, THEIRS));
        t.root.pane_mut(pane).expect("pane").navigate(FILES);
        assert!(t.hand_over_in_pane(pane, FILES, THEIRS));
        assert!(t.shows(THEIRS));
        assert_eq!(t.focused, focused);
    }
}
