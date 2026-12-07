//! A workspace tagged with a paired computer's project keeps the terminal it
//! created on that computer: its own shell, which ctrl-` hides and brings
//! back (`docs/design/remote-workspaces.md`, section 4).
//!
//! Only the host records one, through `terminal-created`, once a create the
//! user confirmed in one of this workspace's panes has opened its terminal
//! there. The host says which creates those are (`shell-pending`) right
//! after the click: a pane showing a create isn't enough, since its id may
//! have been carried from another workspace, or this one closed and another
//! took its pane ids while it waited.
//!
//! A terminal reference's context says how it's shown, not where the shell
//! was started, so nothing else (`replace-in-pane`, a reference's context,
//! the panes' history) ever stands for this workspace's shell.

use hal_sdk::{
    host,
    json::{Persist, Value},
    remote::{self, NEW_TERMINAL, context_project, context_str, tag_parts},
};

use super::Workspaces;
use crate::tiling::How;

/// The shell a workspace created on its tag's computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shell {
    /// The workspace's tag when it was created (`remote:<server>:<path>`).
    pub project: String,
    /// Its pane reference (`remote:<server>:terminal:<id>`, with context).
    pub reference: String,
}

impl Persist for Shell {
    fn to_json(&self) -> Value {
        let mut map = std::collections::BTreeMap::new();
        map.insert("project".into(), self.project.to_json());
        map.insert("reference".into(), self.reference.to_json());
        Value::Object(map)
    }

    fn from_json(value: &Value) -> Option<Self> {
        Some(Shell {
            project: value.get("project").and_then(String::from_json)?,
            reference: value.get("reference").and_then(String::from_json)?,
        })
    }
}

/// Whether terminal `terminal`, which a paired computer opened for the
/// confirmed create `create`, is a shell for a workspace tagged `tag`:
/// `create` is that computer's launcher for that very project, and
/// `terminal` names one of its terminals (`terminal:<id>`, not `new`).
pub fn recordable(tag: &str, create: &str, terminal: &str) -> bool {
    let Some((server, path)) = tag_parts(tag) else { return false };
    let launcher = remote::computer_reference(create) == Some((server, NEW_TERMINAL));
    let opened = remote::computer_reference(terminal).is_some_and(|(s, inner)| {
        s == server
            && inner.strip_prefix("terminal:").is_some_and(|id| !id.is_empty() && id != "new")
    });
    launcher && opened && context_project(create).as_deref() == Some(path)
}

/// Whether `reference` is the terminal launcher of the computer and project
/// `tag` names, whatever create id it carries.
fn launches_for(reference: &str, tag: &str) -> bool {
    let Some((server, path)) = tag_parts(tag) else { return false };
    remote::computer_reference(reference) == Some((server, NEW_TERMINAL))
        && context_project(reference).as_deref() == Some(path)
}

/// Whether launcher `reference` carries a create id (its context's
/// `props`): one the user confirmed somewhere, or that was recovered.
fn carries_create(reference: &str) -> bool {
    context_str(reference, "props").is_some_and(|props| !props.is_empty())
}

/// How many confirmed creates a workspace keeps waiting at once.
const MAX_PENDING: usize = 8;

/// What [`Workspaces::toggle_shell`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggled {
    /// Nothing: no such slot, or its workspace isn't tagged `tag` any more.
    Nothing,
    /// Closed the shell (or the launcher) where it was focused.
    Hidden,
    /// Focused it in pane `.0` of the workspace at index `.1`, shown there
    /// already or opened beside.
    Shown(u32, usize),
}

impl Workspaces {
    /// The workspace whose tree holds pane slot `slot` (`pane-3`). Pane
    /// ids are unique across workspaces, so this is the one the key went to
    /// whichever is in front now. The sidebar and the layout's own view are
    /// in whichever is drawn, so they name none.
    pub(super) fn workspace_of_slot(&self, slot: &str) -> Option<usize> {
        let slot = slot.strip_prefix("hal.layouts/").unwrap_or(slot);
        let pane = slot.strip_prefix("pane-").unwrap_or(slot).split('/').next()?;
        let pane: u32 = pane.parse().ok()?;
        self.list.iter().position(|ws| ws.tiling.has_pane(pane))
    }

    /// `shell-pending`: the user just confirmed create `create` in pane
    /// `pane`, which shows it in front. The workspace holding that pane,
    /// tagged with that computer's project, waits for its terminal: only
    /// then may [`Workspaces::terminal_created`] record it. Whether it did.
    pub fn shell_pending(&mut self, pane: u32, create: &str) -> bool {
        let Some(ws) = self.list.iter_mut().find(|ws| ws.tiling.has_pane(pane)) else {
            return false;
        };
        let tagged = ws.project.as_deref().is_some_and(|tag| launches_for(create, tag));
        if !tagged || !carries_create(create) || ws.tiling.pane_in_front(create) != Some(pane) {
            return false;
        }
        ws.pending.retain(|c| c != create);
        if ws.pending.len() >= MAX_PENDING {
            ws.pending.remove(0);
        }
        ws.pending.push(create.to_owned());
        true
    }

    /// `terminal-created`: terminal `terminal` that a paired computer
    /// opened for the create `create`, confirmed in pane `pane`. Placed in
    /// that pane, in place, only if it still shows `create` (in front or in
    /// a tab behind), in any workspace, tagged or not. Then recorded as its
    /// shell only in the workspace that was waiting for it
    /// ([`Workspaces::shell_pending`]), still tagged with that computer's
    /// project ([`recordable`]). Returns whether it was placed.
    pub fn terminal_created(&mut self, pane: u32, create: &str, terminal: &str) -> bool {
        let Some(ws) = self.list.iter_mut().find(|ws| ws.tiling.has_pane(pane)) else {
            return false;
        };
        if ws.tiling.replace_in_pane_tree(pane, create, terminal).is_none() {
            return false;
        }
        let waited = ws.pending.iter().any(|c| c == create);
        ws.pending.retain(|c| c != create);
        if let Some(tag) =
            ws.project.as_deref().filter(|tag| waited && recordable(tag, create, terminal))
        {
            ws.shell = Some(Shell { project: tag.to_owned(), reference: terminal.to_owned() });
        }
        true
    }

    /// `terminal-closed`: terminal `process` on computer `server` ended
    /// because the user closed it, so no workspace keeps it as its shell,
    /// whatever context its reference carries. Returns whether any did.
    pub fn forget_shell(&mut self, server: &str, process: &str) -> bool {
        let names = |reference: &str| {
            remote::computer_reference(reference).is_some_and(|(s, inner)| {
                s == server && inner.strip_prefix("terminal:") == Some(process)
            })
        };
        let mut forgot = false;
        for ws in &mut self.list {
            if ws.shell.as_ref().is_some_and(|s| names(&s.reference)) {
                ws.shell = None;
                forgot = true;
            }
        }
        forgot
    }

    /// ctrl-` in a workspace tagged `tag`, for the key that went to slot
    /// `slot`: in the workspace whose tree holds that slot, whether or not
    /// it's on screen now, and only while it's still tagged `tag`. Its
    /// recorded shell is focused where it's shown, hidden where it's
    /// focused, or opened beside; without one, its computer's terminal
    /// launcher is, which asks the user to confirm before opening anything.
    /// `entries` lists the computer's pane picker entries for `tag`.
    pub fn toggle_shell(
        &mut self,
        slot: &str,
        tag: &str,
        entries: impl FnOnce(&str) -> Vec<host::CatalogItem>,
    ) -> Toggled {
        let Some(ix) = self.workspace_of_slot(slot) else { return Toggled::Nothing };
        let ws = &self.list[ix];
        if ws.project.as_deref() != Some(tag) || tag_parts(tag).is_none() {
            return Toggled::Nothing;
        }
        let shown = ws.tiling.references();
        // A create this workspace waits for (the user confirmed it here and
        // it's still opening): that one, rather than another launcher that
        // would ask again. Else a plain launcher shown already. A launcher
        // carrying an id from elsewhere (recovered, or copied) is never
        // picked: confirming it again could bring back another
        // workspace's shell.
        let waiting = ws.pending.iter().rev().find(|c| shown.contains(c)).cloned();
        let plain = || shown.iter().find(|r| launches_for(r, tag) && !carries_create(r)).cloned();
        let target = match ws.shell.as_ref().filter(|s| s.project == tag) {
            Some(shell) => shell.reference.clone(),
            None => match waiting.or_else(plain) {
                Some(shown) => shown,
                None => match remote::terminal_launcher(tag, &entries(tag)) {
                    Some(launcher) => launcher,
                    None => return Toggled::Nothing,
                },
            },
        };
        let tiling = &mut self.list[ix].tiling;
        if let Some(pane) = tiling.pane_in_front(&target)
            && tiling.is_focused(pane)
        {
            // Never the workspace's last pane: then it stays.
            return if tiling.close_reference(&target) {
                Toggled::Hidden
            } else {
                Toggled::Nothing
            };
        }
        if !tiling.shows(&target) && tiling.put(&target, How::Beside, None).is_err() {
            return Toggled::Nothing;
        }
        match tiling.bring_forward(&target) {
            Some((pane, _)) => Toggled::Shown(pane, ix),
            None => Toggled::Nothing,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{SPAN, Workspace};
    use super::*;
    use crate::tiling::Tiling;

    const SERVER: &str = "0123456789abcdef";
    const TAG: &str = "remote:0123456789abcdef:/Users/me/app";
    const SITE: &str = "remote:0123456789abcdef:/Users/me/site";
    const CREATE: &str = r#"remote:0123456789abcdef:terminal:new#ctx={"project":"/Users/me/app","props":"{\"create\":\"c1\"}"}"#;
    const LAUNCHER: &str =
        r#"remote:0123456789abcdef:terminal:new#ctx={"project":"/Users/me/app"}"#;

    fn terminal(id: &str) -> String {
        format!(r#"remote:{SERVER}:terminal:{id}#ctx={{"project":"/Users/me/app"}}"#)
    }

    /// Two workspaces tagged `TAG` (the first on screen) and an untagged
    /// third; each shows `CREATE` in a pane. Returns those panes.
    fn tagged() -> (Workspaces, [u32; 3]) {
        let mut w = Workspaces::default();
        w.list.push(Workspace::new(1, Tiling::for_workspace(SPAN, None)));
        w.list.push(Workspace::new(2, Tiling::for_workspace(2 * SPAN, None)));
        let mut panes = [0; 3];
        for (ix, pane) in panes.iter_mut().enumerate() {
            w.list[ix].tiling.put("thread:a", How::Replace, None).unwrap();
            *pane = w.list[ix].tiling.put(CREATE, How::Beside, None).unwrap();
        }
        w.set_project(0, Some(TAG.into()));
        w.set_project(1, Some(TAG.into()));
        // Confirmed there: the host said so. Not the untagged third.
        assert!(w.shell_pending(panes[0], CREATE));
        assert!(w.shell_pending(panes[1], CREATE));
        assert!(!w.shell_pending(panes[2], CREATE));
        (w, panes)
    }

    fn shell(w: &Workspaces, ix: usize) -> Option<&str> {
        w.list[ix].shell.as_ref().map(|s| s.reference.as_str())
    }

    fn none(_: &str) -> Vec<host::CatalogItem> {
        Vec::new()
    }

    #[test]
    fn only_a_confirmed_create_in_its_own_pane_records_the_shell() {
        let (mut w, [p0, p1, _]) = tagged();
        // The generic replacement places it, and records nothing.
        let t1 = terminal("t1");
        assert_eq!(w.replace_in_pane_tree(p0, CREATE, &t1, false), (true, false));
        assert_eq!(shell(&w, 0), None);
        // A slot that moved on (shows the terminal now): neither.
        assert!(!w.terminal_created(p0, CREATE, &terminal("t2")));
        assert_eq!(shell(&w, 0), None);
        // A slot that's gone: neither.
        assert!(!w.terminal_created(999_999, CREATE, &terminal("t2")));
        // Its own pane, still showing the create: placed and recorded.
        assert!(w.terminal_created(p1, CREATE, &terminal("t3")));
        assert!(w.list[1].tiling.shows(&terminal("t3")));
        assert_eq!(shell(&w, 1), Some(terminal("t3").as_str()));
        assert_eq!(w.list[1].shell.as_ref().unwrap().project, TAG);
        // Nothing else changed: no switch.
        assert_eq!(w.active, 0);
    }

    #[test]
    fn a_terminal_for_another_computer_or_project_isnt_recorded() {
        let other_server =
            r#"remote:fedcba9876543210:terminal:new#ctx={"project":"/Users/me/app"}"#;
        let other_project =
            r#"remote:0123456789abcdef:terminal:new#ctx={"project":"/Users/me/site"}"#;
        let no_context = "remote:0123456789abcdef:terminal:new";
        let t = terminal("t1");
        assert!(recordable(TAG, CREATE, &t));
        assert!(recordable(TAG, LAUNCHER, &t));
        assert!(!recordable(TAG, other_server, &t), "another computer's create");
        assert!(!recordable(TAG, other_project, &t), "another project's create");
        assert!(!recordable(TAG, no_context, &t), "a create for B's home");
        assert!(!recordable(SITE, CREATE, &t), "the workspace has another tag");
        assert!(!recordable("/Users/me/app", CREATE, &t), "a local tag");
        let theirs = "remote:fedcba9876543210:terminal:t1";
        assert!(!recordable(TAG, CREATE, theirs), "a terminal on another computer");
        // Placed, but not recorded, for another project's create.
        let (mut w, _) = tagged();
        let pane = w.list[0].tiling.put(other_project, How::Beside, None).unwrap();
        assert!(w.terminal_created(pane, other_project, &t));
        assert_eq!(shell(&w, 0), None);
    }

    #[test]
    fn a_reply_that_isnt_a_terminal_records_nothing() {
        for reply in [
            format!("remote:{SERVER}:terminal:new"),
            format!("remote:{SERVER}:terminal:"),
            format!("remote:{SERVER}:panel:hal.files/pane"),
            format!("remote:{SERVER}:t1"),
            "terminal:t1".to_owned(),
            "/Users/me/app".to_owned(),
        ] {
            assert!(!recordable(TAG, CREATE, &reply), "{reply}");
            let (mut w, [p0, ..]) = tagged();
            w.terminal_created(p0, CREATE, &reply);
            assert_eq!(shell(&w, 0), None, "{reply}");
        }
    }

    #[test]
    fn an_untagged_workspace_places_the_terminal_and_records_nothing() {
        let (mut w, [.., p2]) = tagged();
        assert!(w.terminal_created(p2, CREATE, &terminal("t1")));
        assert!(w.list[2].tiling.shows(&terminal("t1")));
        assert_eq!(shell(&w, 2), None);
    }

    #[test]
    fn a_later_create_replaces_the_record_and_retagging_drops_it() {
        let (mut w, [p0, ..]) = tagged();
        assert!(w.terminal_created(p0, CREATE, &terminal("t1")));
        let again = w.list[0].tiling.put(CREATE, How::Beside, None).unwrap();
        assert!(w.terminal_created(again, CREATE, &terminal("t2")));
        assert_eq!(shell(&w, 0), Some(terminal("t1").as_str()), "not waited for: placed only");
        let again = w.list[0].tiling.put(CREATE, How::Beside, None).unwrap();
        assert!(w.shell_pending(again, CREATE));
        assert!(w.terminal_created(again, CREATE, &terminal("t2")));
        assert_eq!(shell(&w, 0), Some(terminal("t2").as_str()));
        // The same tag again keeps it; another drops it, and coming back
        // doesn't bring it back.
        w.set_project(0, Some(TAG.into()));
        assert_eq!(shell(&w, 0), Some(terminal("t2").as_str()));
        w.set_project(0, Some(SITE.into()));
        assert_eq!(shell(&w, 0), None);
        w.set_project(0, Some(TAG.into()));
        assert_eq!(shell(&w, 0), None);
        w.list[0].shell = Some(Shell { project: TAG.into(), reference: terminal("t4") });
        w.set_project(0, None);
        assert_eq!(shell(&w, 0), None);
    }

    #[test]
    fn the_record_is_saved_with_its_tag_and_old_files_load() {
        let (mut w, [p0, ..]) = tagged();
        assert!(w.terminal_created(p0, CREATE, &terminal("t1")));
        let saved = w.to_json();
        let back = Workspaces::from_json(&saved).unwrap();
        assert_eq!(shell(&back, 0), Some(terminal("t1").as_str()));
        assert_eq!(shell(&back, 1), None);
        assert!(saved.get("list").unwrap().as_array().unwrap()[1].get("shell").is_none());
        // One kept for another tag (an edited file) is dropped.
        let odd = Value::parse(&format!(
            r#"{{"active":0,"list":[{{"id":0,"project":"{SITE}",
               "shell":{{"project":"{TAG}","reference":"remote:{SERVER}:terminal:t1"}}}}]}}"#
        ))
        .unwrap();
        assert_eq!(shell(&Workspaces::from_json(&odd).unwrap(), 0), None);
        let old = Value::parse(&format!(r#"{{"active":0,"list":[{{"id":0,"project":"{TAG}"}}]}}"#))
            .unwrap();
        assert_eq!(shell(&Workspaces::from_json(&old).unwrap(), 0), None);
    }

    /// ctrl-` with the shell recorded: focus it where it's shown, hide it
    /// where it's focused, open it beside where it isn't, all in the
    /// workspace holding the slot.
    #[test]
    fn the_toggle_focuses_hides_and_reopens_the_recorded_shell() {
        let (mut w, [p0, ..]) = tagged();
        assert!(w.terminal_created(p0, CREATE, &terminal("t1")));
        let t1 = terminal("t1");
        let other = w.list[0].tiling.pane_in_front("thread:a").unwrap();
        w.list[0].tiling.focus_pane_for_test(other);
        let slot = format!("pane-{other}");
        // Shown, not focused: focused.
        assert_eq!(w.toggle_shell(&slot, TAG, none), Toggled::Shown(p0, 0));
        assert!(w.list[0].tiling.is_focused(p0));
        // Focused: hidden.
        assert_eq!(w.toggle_shell(&format!("pane-{p0}"), TAG, none), Toggled::Hidden);
        assert!(!w.list[0].tiling.shows(&t1));
        // Gone: opened again, beside, focused; the record stays.
        let Toggled::Shown(pane, 0) = w.toggle_shell(&slot, TAG, none) else { panic!() };
        assert_eq!(w.list[0].tiling.pane_in_front(&t1), Some(pane));
        assert!(w.list[0].tiling.is_focused(pane));
        assert_eq!(shell(&w, 0), Some(t1.as_str()));
    }

    /// Without a record: the computer's launcher, never another shell, a
    /// shell from another workspace, or one by its context.
    #[test]
    fn without_a_record_the_toggle_opens_the_launcher() {
        let (mut w, [p0, p1, _]) = tagged();
        // Workspace 1 has its own shell; workspace 0 shows a shell of B's
        // with this project's context, opened from the picker.
        assert!(w.terminal_created(p1, CREATE, &terminal("t1")));
        assert_eq!(w.replace_in_pane_tree(p0, CREATE, &terminal("t9"), false), (true, false));
        let slot = format!("pane-{p0}");
        let Toggled::Shown(pane, 0) = w.toggle_shell(&slot, TAG, none) else { panic!() };
        assert_eq!(w.list[0].tiling.pane_in_front(LAUNCHER), Some(pane));
        assert!(!w.list[0].tiling.shows(&terminal("t1")));
        // Again: the launcher is focused, so it's hidden.
        assert_eq!(w.toggle_shell(&format!("pane-{pane}"), TAG, none), Toggled::Hidden);
        // The computer's own entry when it lists one.
        let listed = |_: &str| {
            vec![host::CatalogItem {
                plugin: "hal.terminal".into(),
                entry: host::CatalogEntry {
                    reference: LAUNCHER.into(),
                    title: "New terminal on B".into(),
                    icon: None,
                    detail: None,
                    busy: false,
                    status: None,
                    keywords: Vec::new(),
                    resolves_in_place: true,
                },
            }]
        };
        assert!(matches!(w.toggle_shell(&slot, TAG, listed), Toggled::Shown(_, 0)));
        assert!(w.list[0].tiling.shows(LAUNCHER));
    }

    /// Two workspaces with the same tag each toggle their own shell.
    #[test]
    fn two_workspaces_with_one_tag_keep_their_own_shells() {
        let (mut w, [p0, p1, _]) = tagged();
        assert!(w.terminal_created(p0, CREATE, &terminal("t1")));
        assert!(w.terminal_created(p1, CREATE, &terminal("t2")));
        let first = w.list[0].tiling.pane_in_front("thread:a").unwrap();
        let second = w.list[1].tiling.pane_in_front("thread:a").unwrap();
        w.list[0].tiling.focus_pane_for_test(first);
        w.list[1].tiling.focus_pane_for_test(second);
        assert_eq!(w.toggle_shell(&format!("pane-{first}"), TAG, none), Toggled::Shown(p0, 0));
        assert_eq!(w.toggle_shell(&format!("pane-{second}"), TAG, none), Toggled::Shown(p1, 1));
        assert!(!w.list[0].tiling.shows(&terminal("t2")));
        assert!(!w.list[1].tiling.shows(&terminal("t1")));
    }

    /// The key went to a pane of workspace 1, and workspace 0 is on screen
    /// by the time the action arrives: it acts in workspace 1, without
    /// going there; and not at all once that workspace has another tag, or
    /// for a slot that's gone or an untagged workspace's.
    #[test]
    fn the_toggle_acts_in_the_workspace_holding_the_slot() {
        let (mut w, [p0, p1, p2]) = tagged();
        assert!(w.terminal_created(p1, CREATE, &terminal("t2")));
        w.list[1].tiling.close_reference(&terminal("t2"));
        let second = w.list[1].tiling.pane_in_front("thread:a").unwrap();
        let before: Vec<String> = w.list[0].tiling.references();
        assert_eq!(w.active, 0);
        let Toggled::Shown(_, 1) = w.toggle_shell(&format!("pane-{second}"), TAG, none) else {
            panic!()
        };
        assert!(w.list[1].tiling.shows(&terminal("t2")));
        assert_eq!(w.active, 0, "no switch");
        assert_eq!(w.list[0].tiling.references(), before, "nothing in the one on screen");
        // The wrong tag, an untagged workspace, a gone slot: nothing.
        assert_eq!(w.toggle_shell(&format!("pane-{p0}"), SITE, none), Toggled::Nothing);
        assert_eq!(w.toggle_shell(&format!("pane-{p2}"), TAG, none), Toggled::Nothing);
        assert_eq!(w.toggle_shell("pane-999999", TAG, none), Toggled::Nothing);
        assert_eq!(w.toggle_shell("", TAG, none), Toggled::Nothing);
        // The sidebar and the layout's own view name no workspace: the one
        // drawn may have changed before the action came.
        assert_eq!(w.toggle_shell("layout", TAG, none), Toggled::Nothing);
        assert_eq!(w.toggle_shell("sidebar", TAG, none), Toggled::Nothing);
        assert_eq!(w.toggle_shell("hal.layouts/sidebar", TAG, none), Toggled::Nothing);
        w.set_project(1, Some(SITE.into()));
        assert_eq!(w.toggle_shell(&format!("pane-{second}"), TAG, none), Toggled::Nothing);
        // A qualified slot, in workspace 0 (no shell there: the launcher it
        // shows already, focused there).
        let first = w.list[0].tiling.pane_in_front("thread:a").unwrap();
        w.list[0].tiling.focus_pane_for_test(first);
        let slot = format!("hal.layouts/pane-{first}");
        assert_eq!(w.toggle_shell(&slot, TAG, none), Toggled::Shown(p0, 0));
        assert!(!w.list[0].tiling.shows(LAUNCHER));
    }

    /// ctrl-` again while a confirmed create is still opening: that pane
    /// (its launcher with a create id) is focused or hidden, not another
    /// launcher opened beside it to ask again.
    #[test]
    fn a_create_still_opening_is_toggled_not_doubled() {
        let (mut w, [p0, ..]) = tagged();
        let other = w.list[0].tiling.pane_in_front("thread:a").unwrap();
        w.list[0].tiling.focus_pane_for_test(other);
        let panes = w.list[0].tiling.panes().len();
        assert_eq!(w.toggle_shell(&format!("pane-{other}"), TAG, none), Toggled::Shown(p0, 0));
        assert_eq!(w.list[0].tiling.panes().len(), panes, "nothing opened beside");
        assert!(!w.list[0].tiling.shows(LAUNCHER));
        assert_eq!(w.toggle_shell(&format!("pane-{p0}"), TAG, none), Toggled::Hidden);
        assert!(!launches_for(CREATE, SITE));
        assert!(!launches_for(&terminal("t1"), TAG));
    }

    /// The workspace a create was confirmed in closes while it waits, and
    /// a new one with the same tag takes its id and pane ids, showing that
    /// launcher again: the terminal is placed there, never recorded.
    #[test]
    fn a_closed_workspaces_create_isnt_recorded_by_its_successor() {
        let (mut w, [_, p1, _]) = tagged();
        // Kept on the workspace, whichever is on screen.
        assert_eq!(w.list[1].pending, [CREATE]);
        let id = w.list[1].id;
        assert!(w.close(1));
        // As `insert_new` makes one, with its free id (the closed one's).
        assert_eq!(w.free_id(), id, "the same id again");
        w.list.push(Workspace::new(id, Tiling::for_workspace(SPAN, None)));
        let ix = w.list.len() - 1;
        w.set_project(ix, Some(TAG.into()));
        w.list[ix].tiling.put("thread:a", How::Replace, None).unwrap();
        let pane = w.list[ix].tiling.put(CREATE, How::Beside, None).unwrap();
        assert_eq!(pane, p1, "the same pane id again");
        assert!(w.terminal_created(pane, CREATE, &terminal("t1")));
        assert!(w.list[ix].tiling.shows(&terminal("t1")));
        assert_eq!(shell(&w, ix), None);
        // A new tag drops what waited, too.
        let (mut w, [p0, ..]) = tagged();
        w.set_project(0, Some(SITE.into()));
        w.set_project(0, Some(TAG.into()));
        assert!(w.terminal_created(p0, CREATE, &terminal("t1")));
        assert_eq!(shell(&w, 0), None);
    }

    /// ctrl-` with no shell recorded, in a workspace showing a launcher
    /// with a create id it didn't confirm (recovered, or copied from a
    /// sibling with the same tag): a plain launcher opens beside; the
    /// carried one isn't picked, and only the host makes a create wait.
    #[test]
    fn the_toggle_never_picks_a_carried_create() {
        let (mut w, [p0, ..]) = tagged();
        w.list[0].pending.clear();
        let other = w.list[0].tiling.pane_in_front("thread:a").unwrap();
        w.list[0].tiling.focus_pane_for_test(other);
        let Toggled::Shown(pane, 0) = w.toggle_shell(&format!("pane-{other}"), TAG, none) else {
            panic!()
        };
        assert_ne!(pane, p0);
        assert_eq!(w.list[0].tiling.pane_in_front(LAUNCHER), Some(pane));
        assert!(w.list[0].tiling.is_focused(pane));
        // Neither a plain launcher, another project's, nor one behind.
        assert!(!w.shell_pending(pane, LAUNCHER));
        assert!(!carries_create(LAUNCHER));
        assert!(carries_create(CREATE));
    }
}
