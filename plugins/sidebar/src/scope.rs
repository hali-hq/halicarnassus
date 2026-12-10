//! The sidebar's scope: all projects, or the workspace's project. Each
//! workspace keeps its own choice (by its id, `workspace::ids`); one that
//! never chose goes by the shared choice made before scopes were per
//! workspace. Only an explicit workspace project tag narrows the list, so
//! focusing a thread from another project can't move it.

use std::collections::{BTreeMap, BTreeSet};

use hal_sdk::*;

pub(super) const FOLLOW: &str = "follow-workspace-project";

/// Each workspace's own choice: `<id>=on` or `<id>=off`, a line each.
const BY_WORKSPACE: &str = "follow-workspace-project/by-workspace";

/// The workspaces whose list shows the "All threads" tab, an id a line, and
/// `shared` for the list outside the tiling layout. The rest show "Now".
const ALL_TAB: &str = "tab-all-threads";

#[derive(Default)]
pub(super) struct Scope {
    /// The shared choice: what a workspace that never chose follows.
    shared: bool,
    /// Each workspace's own choice, by its id.
    by_workspace: BTreeMap<u32, bool>,
    /// The workspaces on the "All threads" tab ([`ALL_TAB`]); a new one
    /// starts on "Now".
    all_tab: BTreeSet<u32>,
    /// The list outside the tiling layout is on "All threads".
    all_tab_shared: bool,
    /// The workspace on screen, as [`Scope::refresh`] last read it (none
    /// outside the tiling layout, which goes by the shared choice).
    current: Option<u32>,
    /// What the command state says.
    published: Option<bool>,
    menu: Option<Menu>,
}

struct Menu {
    view: u64,
    follow: bool,
}

/// How the scope names the project it follows: a short name (the search
/// field's placeholder) and a full one (the button's tooltip). A folder on
/// this device: its folder's name and its path. A paired computer's project
/// (`remote:<server>:<path>`): its name, and "<name> on <computer>", as the
/// list's section for that computer says it.
pub fn project_names(project: &str) -> (String, String) {
    let Some(scope) = super::remote::Scope::of(Some(project)) else {
        let name = std::path::Path::new(project).file_name().and_then(|s| s.to_str());
        return (name.unwrap_or(project).to_owned(), project.to_owned());
    };
    let name = host::remote_threads(scope.server)
        .and_then(|share| share.projects.into_iter().find(|p| p.id == project))
        .map(|p| p.name);
    remote_names(project, name, hal_sdk::remote::display_name(scope.server))
}

/// [`project_names`] for a paired computer's `project`, named `name` there
/// (else its folder's name) on the computer called `computer` (if paired).
fn remote_names(project: &str, name: Option<String>, computer: Option<String>) -> (String, String) {
    let name = name.filter(|n| !n.is_empty()).unwrap_or_else(|| {
        let path = project.splitn(3, ':').nth(2).unwrap_or(project);
        let folder = path.trim_end_matches('/').rsplit('/').next().unwrap_or(path);
        if folder.is_empty() { path.to_owned() } else { folder.to_owned() }
    });
    let full = match computer {
        Some(computer) => format!("{name} on {computer}"),
        None => name.clone(),
    };
    (name, full)
}

fn parse_saved(saved: &str) -> BTreeMap<u32, bool> {
    saved
        .lines()
        .filter_map(|line| {
            let (id, on) = line.split_once('=')?;
            Some((id.trim().parse().ok()?, on.trim() == "on"))
        })
        .collect()
}

/// Drop the choices of workspaces not in `ids`. Returns whether any went.
fn prune(by_workspace: &mut BTreeMap<u32, bool>, ids: &[u32]) -> bool {
    let before = by_workspace.len();
    by_workspace.retain(|id, _| ids.contains(id));
    by_workspace.len() != before
}

/// [`ALL_TAB`]'s lines: the workspace ids, and whether `shared` is there.
fn parse_tabs(saved: &str) -> (BTreeSet<u32>, bool) {
    let shared = saved.lines().any(|l| l.trim() == "shared");
    (saved.lines().filter_map(|l| l.trim().parse().ok()).collect(), shared)
}

fn format_tabs(ids: &BTreeSet<u32>, shared: bool) -> String {
    let mut lines: Vec<String> = ids.iter().map(u32::to_string).collect();
    if shared {
        lines.push("shared".to_owned());
    }
    lines.join("\n")
}

fn format_saved(by_workspace: &BTreeMap<u32, bool>) -> String {
    by_workspace
        .iter()
        .map(|(id, on)| format!("{id}={}", if *on { "on" } else { "off" }))
        .collect::<Vec<_>>()
        .join("\n")
}

impl Scope {
    pub fn toggle_menu(&mut self, view: u64) {
        if self.menu.take().is_none_or(|m| m.view != view) {
            self.menu = Some(Menu { view, follow: self.follows() });
            host::focus_view_itself(view);
        }
    }

    pub fn close_menu(&mut self) {
        self.menu = None;
    }

    /// Consume list keys while the chooser has focus.
    pub fn menu_key(&mut self, view: u64, key: &str) -> bool {
        let Some(menu) = self.menu.as_mut().filter(|m| m.view == view) else { return false };
        match key {
            "prev" => menu.follow = false,
            "next" => menu.follow = true,
            "leave" => self.close_menu(),
            "open" => {
                let follow = menu.follow;
                self.choose(follow);
            }
            _ => {}
        }
        true
    }

    pub fn load(&mut self) {
        self.shared = host::kv_get(FOLLOW).as_deref() == Some("on");
        self.by_workspace =
            host::kv_get(BY_WORKSPACE).as_deref().map(parse_saved).unwrap_or_default();
        (self.all_tab, self.all_tab_shared) =
            host::kv_get(ALL_TAB).as_deref().map(parse_tabs).unwrap_or_default();
        self.refresh();
    }

    /// Read which workspace is on screen again (the layout published its
    /// ids, or the layout changed): its choice goes in the command state,
    /// and workspaces that are gone lose theirs, so a new one that reuses
    /// an id starts from the shared choice.
    pub fn refresh(&mut self) {
        if self.take_ids(&hal_sdk::workspace::ids()) {
            self.save();
            self.save_tabs();
        }
        self.publish();
    }

    /// [`Scope::refresh`] with the layout's `ids`, the one on screen first.
    /// Returns whether a closed workspace's choice went (to save).
    fn take_ids(&mut self, ids: &[u32]) -> bool {
        self.current = ids.first().copied();
        // No ids: another layout, or the layout hasn't said yet.
        if ids.is_empty() {
            return false;
        }
        let tabs = self.all_tab.len();
        self.all_tab.retain(|id| ids.contains(id));
        prune(&mut self.by_workspace, ids) | (self.all_tab.len() != tabs)
    }

    fn save_tabs(&self) {
        let saved = format_tabs(&self.all_tab, self.all_tab_shared);
        host::kv_set(ALL_TAB, (!saved.is_empty()).then_some(saved.as_str()));
    }

    /// Whether the list on screen shows the "All threads" tab (else "Now").
    pub fn all_threads(&self) -> bool {
        match self.current {
            Some(id) => self.all_tab.contains(&id),
            None => self.all_tab_shared,
        }
    }

    /// The list on screen shows "All threads" (`all`) or "Now" from now on.
    pub fn set_all_threads(&mut self, all: bool) {
        let changed = match self.current {
            Some(id) if all => self.all_tab.insert(id),
            Some(id) => self.all_tab.remove(&id),
            None => std::mem::replace(&mut self.all_tab_shared, all) != all,
        };
        if changed {
            self.save_tabs();
        }
    }

    fn save(&self) {
        let saved = format_saved(&self.by_workspace);
        host::kv_set(BY_WORKSPACE, (!saved.is_empty()).then_some(saved.as_str()));
    }

    /// Whether the workspace on screen follows its project.
    pub fn follows(&self) -> bool {
        self.follows_in(self.current)
    }

    fn follows_in(&self, workspace: Option<u32>) -> bool {
        workspace.and_then(|id| self.by_workspace.get(&id).copied()).unwrap_or(self.shared)
    }

    /// The workspace on screen's choice is `follow` (the shared one outside
    /// the tiling layout).
    pub fn choose(&mut self, follow: bool) {
        self.menu = None;
        match self.current {
            Some(id) => {
                if self.by_workspace.insert(id, follow) != Some(follow) {
                    self.save();
                }
            }
            None if self.shared != follow => {
                self.shared = follow;
                host::kv_set(FOLLOW, follow.then_some("on"));
            }
            None => {}
        }
        self.publish();
    }

    /// Flip the workspace on screen's choice (the command).
    pub fn toggle(&mut self) {
        self.choose(!self.follows());
    }

    /// The command state says the workspace on screen's choice.
    fn publish(&mut self) {
        let follow = self.follows();
        if self.published != Some(follow) {
            self.published = Some(follow);
            host::set_command_state(FOLLOW, &CommandState { title: None, on: Some(follow) });
        }
    }

    /// The project the list is narrowed to: the workspace on screen's tag,
    /// if it follows it.
    pub fn project(&self) -> Option<String> {
        if self.follows() { host::current_workspace()?.project } else { None }
    }

    /// `project`: what it's narrowed to, as [`project_names`]' full name.
    pub fn button(&self, view: u64, project: Option<&str>) -> El {
        let follow = self.follows();
        let tip = match (follow, project) {
            (_, Some(name)) => format!("Following workspace project · {name}"),
            (true, None) => "Following workspace · No project assigned".into(),
            (false, _) => "Search scope · All projects".into(),
        };
        let menu = self.menu.as_ref().filter(|m| m.view == view);
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .px(3.)
            .h(super::FIELD_H - 4.)
            .text_color(if follow { "accent" } else { "text-muted" })
            .tooltip(tip)
            .on_click("scope-menu")
            .child(icon("search").size(13.))
            .child(icon("chevron-down").size(10.))
            .when_some(menu, |button, selection| {
                let mut menu = ui::menu_frame(OverlayAnchor::BelowLeft, "close-scope")
                    .id("sidebar-scope-menu")
                    .mt(2.)
                    .w(214.);
                for (label, choice, action) in [
                    ("All projects", false, "scope-all"),
                    ("Follow workspace project", true, "scope-follow"),
                ] {
                    menu = menu.child(
                        ui::menu_item(label)
                            .selected(self.follows() == choice)
                            .highlighted(selection.follow == choice)
                            .on_click(action),
                    );
                }
                button.child(menu)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_workspace_keeps_its_own_choice_and_others_use_the_shared_one() {
        let scope = Scope {
            shared: true,
            by_workspace: parse_saved("3=off\n5=on\njunk\n7=maybe"),
            ..Default::default()
        };
        assert_eq!(scope.by_workspace, BTreeMap::from([(3, false), (5, true), (7, false)]));
        assert!(!scope.follows_in(Some(3)));
        assert!(scope.follows_in(Some(5)));
        // Never chose, or outside the tiling layout: the shared choice.
        assert!(scope.follows_in(Some(4)));
        assert!(scope.follows_in(None));
        assert_eq!(format_saved(&scope.by_workspace), "3=off\n5=on\n7=off");
    }

    #[test]
    fn another_layout_goes_by_the_shared_choice() {
        let mut scope = Scope {
            shared: false,
            by_workspace: BTreeMap::from([(2, true)]),
            ..Default::default()
        };
        assert!(!scope.take_ids(&[2, 0]));
        assert!(scope.follows());
        // Classic or focus: no workspace ids, so no workspace's choice.
        assert!(!scope.take_ids(&[]));
        assert_eq!(scope.current, None);
        assert!(!scope.follows());
        // Its choice stays for when tiling comes back.
        assert_eq!(scope.by_workspace, BTreeMap::from([(2, true)]));
    }

    #[test]
    fn each_workspace_remembers_its_tab_and_a_new_one_starts_on_now() {
        let (ids, shared) = parse_tabs("3\nshared\njunk\n5");
        assert_eq!((ids.clone(), shared), (BTreeSet::from([3, 5]), true));
        assert_eq!(format_tabs(&ids, shared), "3\n5\nshared");
        let mut scope = Scope { all_tab: ids, all_tab_shared: shared, ..Default::default() };
        scope.current = Some(3);
        assert!(scope.all_threads());
        // Never chose: "Now".
        scope.current = Some(4);
        assert!(!scope.all_threads());
        // Outside the tiling layout: the shared choice.
        scope.current = None;
        assert!(scope.all_threads());
        // Workspace 5 closed: a new workspace that gets its id starts on "Now".
        assert!(scope.take_ids(&[3, 4]));
        assert_eq!(scope.all_tab, BTreeSet::from([3]));
        assert!(!scope.take_ids(&[3, 4]));
    }

    #[test]
    fn closed_workspaces_lose_their_choice() {
        let mut by_workspace = BTreeMap::from([(3, false), (5, true)]);
        assert!(!prune(&mut by_workspace, &[5, 3, 8]));
        assert!(prune(&mut by_workspace, &[5, 8]));
        assert_eq!(by_workspace, BTreeMap::from([(5, true)]));
    }

    #[test]
    fn a_remote_project_is_named_with_its_computer() {
        const APP: &str = "remote:0123456789abcdef:/Users/me/app";
        let named = |name: Option<&str>, computer: Option<&str>| {
            remote_names(APP, name.map(str::to_owned), computer.map(str::to_owned))
        };
        assert_eq!(
            named(Some("Example app"), Some("Ada's MacBook Pro")),
            ("Example app".to_owned(), "Example app on Ada's MacBook Pro".to_owned())
        );
        // Not in the share yet: its folder's name; not paired: no computer.
        assert_eq!(named(None, None), ("app".to_owned(), "app".to_owned()));
        assert_eq!(remote_names("remote:0123456789abcdef:/Users/me/app/", None, None).0, "app");
    }
}
