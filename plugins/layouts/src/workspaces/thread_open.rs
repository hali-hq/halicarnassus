//! Routing for automatic thread opens. Explicit pane placement and active-thread
//! changes use the existing tiling entry points.

use super::Workspaces;
use crate::{OpenOrigin, settings::OpenThreadPlacement, tiling::How};
use hal_sdk::ThreadParent;

#[cfg(test)]
mod tests;

/// Bounds parent lookups even when every ancestor is distinct.
const MAX_ANCESTOR_DEPTH: usize = 32;

pub(crate) struct ThreadLanding {
    pub pane: u32,
    pub changed: bool,
}

impl Workspaces {
    /// Bring forward or place a thread and report whether the layout changed.
    /// The caller hands the landed pane keyboard focus.
    pub(crate) fn place_thread(
        &mut self,
        thread: &str,
        reference: &str,
        origin: OpenOrigin,
        default: OpenThreadPlacement,
        parent_of: impl Fn(&str) -> Option<ThreadParent>,
        project_of: impl FnOnce(&str) -> Option<String>,
    ) -> Option<ThreadLanding> {
        if let Some((pane, changed)) = self.tiling_mut().bring_forward(reference) {
            return Some(ThreadLanding { pane, changed });
        }
        if let Some(ix) = self.elsewhere(reference) {
            self.go(ix);
            let (pane, _) = self.tiling_mut().bring_forward(reference)?;
            return Some(ThreadLanding { pane, changed: true });
        }

        if let Some((ix, pane)) = self.open_ancestor(thread, parent_of) {
            self.go(ix);
            let pane = self.tiling_mut().tab_with_ancestor(pane, reference)?;
            return Some(ThreadLanding { pane, changed: true });
        }

        let jumped = self.list.iter().any(|ws| ws.project.is_some())
            && project_of(thread)
                .and_then(|project| self.other_project_workspace(&project))
                .is_some_and(|ix| self.go(ix));
        let how =
            if !jumped && origin == OpenOrigin::Navigate { How::Replace } else { default.how() };
        let pane = self.tiling_mut().place_thread(reference, how)?;
        Some(ThreadLanding { pane, changed: true })
    }

    fn open_ancestor(
        &self,
        thread: &str,
        parent_of: impl Fn(&str) -> Option<ThreadParent>,
    ) -> Option<(usize, u32)> {
        let mut seen = vec![thread.to_owned()];
        for _ in 0..MAX_ANCESTOR_DEPTH {
            let Some(ThreadParent::Thread(parent)) = parent_of(seen.last()?) else { break };
            if parent.is_empty() || seen.contains(&parent) {
                break;
            }
            let reference = format!("thread:{parent}");
            if let Some(pane) = self.tiling().pane_of_tab(&reference) {
                return Some((self.active, pane));
            }
            if let Some(found) = self
                .others_by_recency()
                .find_map(|ix| self.list[ix].tiling.pane_of_tab(&reference).map(|pane| (ix, pane)))
            {
                return Some(found);
            }
            seen.push(parent);
        }
        None
    }

    fn other_project_workspace(&self, project: &str) -> Option<usize> {
        let matches = |ix: usize| self.list[ix].project.as_deref() == Some(project);
        if matches(self.active) {
            return None;
        }
        self.others_by_recency().find(|&ix| matches(ix))
    }
}
