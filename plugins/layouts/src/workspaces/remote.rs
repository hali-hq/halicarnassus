//! Workspaces tagged with a paired computer's project
//! (`remote:<server>:<path there>`, `docs/design/remote-workspaces.md`): what
//! their tabs say, and the tab menu's computer groups.
//!
//! Nothing of the computer's names is saved: the tag is its server's id and
//! that computer's own project path, and the names are read live from
//! `remote-servers` and `remote-threads`. A forgotten computer's tag stays,
//! marked so, and comes back by itself when the same computer is paired again.

use std::cell::{OnceCell, RefCell};
use std::collections::BTreeMap;

use hal_sdk::{
    host::{self, Project, RemoteServerState, RemoteShare},
    remote::{self, Computers},
};

/// What tabs and the menu read about projects, here and on paired
/// computers, read once per use and only as needed.
pub struct Places {
    /// This device's projects.
    pub projects: Vec<Project>,
    computers: OnceCell<Computers>,
    shares: RefCell<BTreeMap<String, Option<RemoteShare>>>,
}

impl Places {
    /// This device's projects now; paired computers' when first asked.
    pub fn read() -> Self {
        Places::with(host::projects())
    }

    pub fn with(projects: Vec<Project>) -> Self {
        Places { projects, computers: OnceCell::new(), shares: RefCell::default() }
    }

    /// The paired computers.
    pub fn computers(&self) -> &Computers {
        self.computers.get_or_init(Computers::read)
    }

    /// What paired computer `server` shares, as last heard: read once per
    /// render, the tab and its menu sharing it.
    pub(super) fn share(&self, server: &str) -> Option<RemoteShare> {
        (self.shares.borrow_mut())
            .entry(server.to_owned())
            .or_insert_with(|| host::remote_threads(server))
            .clone()
    }

    /// Workspace tag `tag`, if it's a paired (or forgotten) computer's.
    pub fn remote_tag(&self, tag: &str) -> Option<RemoteTag> {
        let server = remote::server_id(tag)?;
        let computers = self.computers();
        let name = computers.name(server).map(str::to_owned);
        let share = if name.is_some() { self.share(server) } else { None };
        remote_tag(tag, name, share.as_ref())
    }

    #[cfg(test)]
    pub fn with_remote(
        projects: Vec<Project>,
        computers: Computers,
        shares: Vec<(String, RemoteShare)>,
    ) -> Self {
        let shares = shares.into_iter().map(|(s, share)| (s, Some(share))).collect();
        Places { projects, computers: OnceCell::from(computers), shares: RefCell::new(shares) }
    }
}

/// Where a remote tag's project stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagState {
    /// Paired, and listed (or not heard from yet on this connection).
    Here,
    /// Paired, but its list on this connection doesn't have it (moved or
    /// removed there).
    Gone,
    /// Its computer was forgotten: it routes nowhere until that computer
    /// is paired again.
    Forgotten,
}

/// What a workspace tagged with a paired computer's project shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteTag {
    /// The computer's server id.
    pub server: String,
    /// The project's name there, else its folder's name (before its list
    /// came, or once it's gone).
    pub name: String,
    /// Its folder there: display text only.
    pub path: String,
    /// The computer's name, told apart from look-alikes; none once forgotten.
    pub computer: Option<String>,
    pub state: TagState,
    /// How it reads among that computer's projects: `name`, or with its
    /// path when another reads the same ([`remote::project_label`]).
    pub label: String,
}

/// [`RemoteTag`] for `tag`, given its computer's (disambiguated) name if it's
/// paired, and what that computer shares.
pub fn remote_tag(
    tag: &str,
    computer: Option<String>,
    share: Option<&RemoteShare>,
) -> Option<RemoteTag> {
    let (server, path) = tag.strip_prefix(remote::PREFIX)?.split_once(':')?;
    remote::server_id(tag)?;
    let project = share.and_then(|s| s.projects.iter().find(|p| p.id == tag));
    let name = project
        .map(|p| p.name.trim())
        .filter(|n| !n.is_empty())
        .map_or_else(|| remote::project_name(path).to_owned(), str::to_owned);
    let state = match (&computer, share) {
        (None, _) => TagState::Forgotten,
        (Some(_), Some(s)) if s.synced && project.is_none() => TagState::Gone,
        (Some(_), _) => TagState::Here,
    };
    let label = share.map_or_else(|| name.clone(), |s| remote::project_label(&s.projects, path));
    Some(RemoteTag {
        server: server.to_owned(),
        name,
        path: path.to_owned(),
        computer,
        state,
        label,
    })
}

impl RemoteTag {
    /// What the tab's tooltip says (before its key).
    pub fn tooltip(&self) -> String {
        let name = &self.label;
        match (&self.computer, self.state) {
            (Some(computer), TagState::Here) => format!("{name} on {computer}"),
            (Some(computer), TagState::Gone) => format!("{name} isn't on {computer} any more"),
            _ => format!(
                "{name}, on a computer that was forgotten: pair it again, or pick another \
                 project"
            ),
        }
    }
}

/// A row of the tab menu's computer groups.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteRow {
    /// A computer's heading: not pickable, and the arrow keys skip it.
    /// `connecting`: it hasn't sent its projects since launch.
    Computer { server: String, name: String, connecting: bool },
    /// One of its projects: the qualified id (the tag), its name and path.
    /// `offline`: what it shared last, greyed but pickable.
    Project { id: String, name: String, path: String, offline: bool },
}

/// The computer groups, in Settings' order: each paired computer's heading,
/// then its projects. Computers that need pairing again aren't listed.
pub fn remote_rows(
    computers: &Computers,
    share: impl Fn(&str) -> Option<RemoteShare>,
) -> Vec<RemoteRow> {
    let mut rows = Vec::new();
    for server in computers.servers() {
        if server.state == RemoteServerState::Unpaired {
            continue;
        }
        let share = share(&server.id);
        let projects = share.map(|s| s.projects).unwrap_or_default();
        rows.push(RemoteRow::Computer {
            server: server.id.clone(),
            name: computers.name(&server.id).unwrap_or(&server.name).to_owned(),
            connecting: projects.is_empty() && !server.synced,
        });
        let offline = server.state != RemoteServerState::Connected;
        rows.extend(projects.into_iter().map(|p| RemoteRow::Project {
            id: p.id,
            name: p.name,
            path: p.path,
            offline,
        }));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use hal_sdk::host::{RemoteProject, RemoteServer};

    pub const B: &str = "0123456789ab3f9a";
    const C: &str = "fedcba98765b3f9a";

    pub fn server(id: &str, name: &str, state: RemoteServerState, synced: bool) -> RemoteServer {
        RemoteServer { id: id.into(), name: name.into(), initials: None, state, synced }
    }

    pub fn share(server: &str, synced: bool, projects: &[(&str, &str)]) -> RemoteShare {
        RemoteShare {
            synced,
            projects: projects
                .iter()
                .map(|(path, name)| RemoteProject {
                    id: format!("remote:{server}:{path}"),
                    path: (*path).into(),
                    name: (*name).into(),
                    threads: Vec::new(),
                    git: None,
                })
                .collect(),
            threads: Vec::new(),
        }
    }

    #[test]
    fn a_remote_tags_name_comes_from_its_computer_then_its_folder() {
        let tag = format!("remote:{B}:/Users/me/app");
        let listed = share(B, true, &[("/Users/me/app", "Shop app")]);
        let here = remote_tag(&tag, Some("Ada's MacBook Pro".into()), Some(&listed)).unwrap();
        assert_eq!(here.name, "Shop app");
        assert_eq!(here.state, TagState::Here);
        assert_eq!(here.tooltip(), "Shop app on Ada's MacBook Pro");
        // Before its list came (a cold start with it offline): the folder's name.
        let cold = remote_tag(&tag, Some("Ada's MacBook Pro".into()), None).unwrap();
        assert_eq!((cold.name.as_str(), cold.state), ("app", TagState::Here));
        let unsynced = share(B, false, &[]);
        let waiting = remote_tag(&tag, Some("Ada's MacBook Pro".into()), Some(&unsynced)).unwrap();
        assert_eq!(waiting.state, TagState::Here);
        // Listed on this connection without it: gone there.
        let other = share(B, true, &[("/Users/me/other", "other")]);
        let gone = remote_tag(&tag, Some("Ada's MacBook Pro".into()), Some(&other)).unwrap();
        assert_eq!(gone.state, TagState::Gone);
        assert_eq!(gone.tooltip(), "app isn't on Ada's MacBook Pro any more");
        // Forgotten: kept, routes nowhere.
        let forgotten = remote_tag(&tag, None, None).unwrap();
        assert_eq!(forgotten.state, TagState::Forgotten);
        assert!(forgotten.tooltip().contains("forgotten"), "{}", forgotten.tooltip());
        // Not a remote tag.
        assert_eq!(remote_tag("/Users/me/app", None, None), None);
    }

    #[test]
    fn a_remote_tagged_workspace_is_labelled_and_found_by_its_projects_name() {
        use crate::workspaces::Workspaces;
        let computers = Computers::from_parts(
            vec![server(B, "Ada's MacBook Pro", RemoteServerState::Offline, false)],
            Vec::new(),
        );
        let places = Places::with_remote(
            Vec::new(),
            computers,
            vec![(B.into(), share(B, false, &[("/Users/me/app", "Shop app")]))],
        );
        let mut w = Workspaces::default();
        w.list[0].project = Some(format!("remote:{B}:/Users/me/app"));
        assert_eq!(w.label(0, &places).as_deref(), Some("Shop app"));
        assert_eq!(w.find("shop APP", &places), Ok(0));
        // Its own name wins.
        w.list[0].name = Some("Checkout".into());
        assert_eq!(w.label(0, &places).as_deref(), Some("Checkout"));
        // A forgotten computer's tag: the folder's name, still found by it.
        w.list[0].name = None;
        w.list[0].project = Some("remote:fedcba9876543210:/srv/web".into());
        assert_eq!(w.label(0, &places).as_deref(), Some("web"));
    }

    #[test]
    fn two_projects_with_one_name_show_their_paths() {
        let tag = format!("remote:{B}:/Users/me/a/app");
        let listed = share(B, true, &[("/Users/me/a/app", "app"), ("/Users/me/b/app", "App")]);
        let t = remote_tag(&tag, Some("Box".into()), Some(&listed)).unwrap();
        assert_eq!(t.label, "app (/Users/me/a/app)");
        assert_eq!(t.tooltip(), "app (/Users/me/a/app) on Box");
        // A name that reads like another's label doesn't pass for it.
        let listed = share(
            B,
            true,
            &[
                ("/Users/me/a/app", "app"),
                ("/Users/me/b/app", "app"),
                ("/x", "app (/Users/me/a/app)"),
            ],
        );
        let t = remote_tag(&tag, Some("Box".into()), Some(&listed)).unwrap();
        assert_eq!(t.tooltip(), "/Users/me/a/app on Box");
    }

    #[test]
    fn the_menu_lists_each_paired_computers_projects_under_its_heading() {
        use RemoteServerState as S;
        let computers = Computers::from_parts(
            vec![
                server(B, "Box", S::Connected, true),
                server(C, "Box", S::Offline, false),
                server("1111111111111111", "Old laptop", S::Unpaired, false),
                server("2222222222222222", "Server", S::Connecting, false),
            ],
            Vec::new(),
        );
        let shares = |id: &str| match id {
            B => Some(share(B, true, &[("/srv/api", "api")])),
            C => Some(share(C, false, &[("/srv/web", "web")])),
            _ => None,
        };
        let rows = remote_rows(&computers, shares);
        assert_eq!(
            rows,
            [
                // Same name, same last four digits: told apart by more.
                RemoteRow::Computer {
                    server: B.into(),
                    name: "Box (…ab3f9a)".into(),
                    connecting: false
                },
                RemoteRow::Project {
                    id: format!("remote:{B}:/srv/api"),
                    name: "api".into(),
                    path: "/srv/api".into(),
                    offline: false,
                },
                RemoteRow::Computer {
                    server: C.into(),
                    name: "Box (…5b3f9a)".into(),
                    connecting: false
                },
                // Offline: what it shared last, greyed but pickable.
                RemoteRow::Project {
                    id: format!("remote:{C}:/srv/web"),
                    name: "web".into(),
                    path: "/srv/web".into(),
                    offline: true,
                },
                // Not heard from since launch; the unpaired one isn't listed.
                RemoteRow::Computer {
                    server: "2222222222222222".into(),
                    name: "Server".into(),
                    connecting: true,
                },
            ]
        );
    }
}
