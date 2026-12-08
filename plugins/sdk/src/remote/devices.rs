//! Which device's threads and panels a pane picker or ⌘K lists: a row of
//! chips under the search field (This Mac, each paired computer, All), and
//! what each one lists ([`device_catalog`]). The picker and ⌘K both open on
//! the workspace's device ([`Device::of_place`]), so nothing changes until
//! the user picks another chip (or steps with ⌘[ and ⌘]).

use super::{Computers, pane_server, server_id, this_device_mark};
use crate::{CatalogItem, El, ExtensionRef, Styled as _, div};

/// A chip in the device row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Device {
    /// This Mac's own threads and panels.
    #[default]
    ThisMac,
    /// A paired computer's (its server's id).
    Computer(String),
    /// Every device's, each row with its computer's mark.
    All,
}

/// What the chip for this computer says (a Mac, Windows or Linux alike).
pub const THIS_COMPUTER: &str = "This computer";

impl Device {
    /// The device a workspace about `place` (a thread or project, any
    /// computer's) is on: a paired computer's, else This Mac.
    pub fn of_place(place: Option<&str>, paired: impl Fn(&str) -> bool) -> Device {
        match place.and_then(server_id).filter(|s| paired(s)) {
            Some(server) => Device::Computer(server.to_owned()),
            None => Device::ThisMac,
        }
    }

    /// Whether this chip lists `reference` (a thread, panel or other pane
    /// reference, or a qualified project): its computer is this one.
    pub fn holds(&self, reference: &str) -> bool {
        match self {
            Device::ThisMac => pane_server(reference).is_none(),
            Device::Computer(server) => pane_server(reference) == Some(server.as_str()),
            Device::All => true,
        }
    }

    /// Whether this chip lists paired computer `server`'s lists.
    pub fn lists(&self, server: &str) -> bool {
        match self {
            Device::ThisMac => false,
            Device::Computer(s) => s == server,
            Device::All => true,
        }
    }

    /// How it's written in an action: `this`, `all` or the server's id.
    pub fn key(&self) -> &str {
        match self {
            Device::ThisMac => "this",
            Device::Computer(server) => server,
            Device::All => "all",
        }
    }

    /// The device [`Device::key`] wrote.
    pub fn from_key(key: &str) -> Device {
        match key {
            "this" => Device::ThisMac,
            "all" => Device::All,
            server => Device::Computer(server.to_owned()),
        }
    }
}

/// The chips there are, in order: This Mac, each paired computer (in
/// Settings' order), All. None when no computer is paired.
pub fn devices(servers: &[crate::host::RemoteServer]) -> Vec<Device> {
    if servers.is_empty() {
        return Vec::new();
    }
    let mut out = vec![Device::ThisMac];
    out.extend(servers.iter().map(|s| Device::Computer(s.id.clone())));
    out.push(Device::All);
    out
}

/// The chip after (or with `back`, before) `current` among `devices`,
/// wrapping round; `current` itself when there are none.
pub fn step(devices: &[Device], current: &Device, back: bool) -> Device {
    let len = devices.len();
    if len == 0 {
        return current.clone();
    }
    let at = devices.iter().position(|d| d == current).unwrap_or(0);
    let next = if back { (at + len - 1) % len } else { (at + 1) % len };
    devices[next].clone()
}

/// What `selected` lists when `devices` are the chips there are: with none
/// (no computer paired), everything, as before there were chips.
pub fn effective(devices: &[Device], selected: &Device) -> Device {
    if devices.is_empty() { Device::All } else { selected.clone() }
}

/// What a paired computer offers a picker or ⌘K: read from the host by the
/// caller, once per render.
#[derive(Clone, Debug)]
pub struct ComputerOffer {
    /// Its server's id.
    pub server: String,
    /// Its threads as catalog entries (`thread:remote:<server>:…`), in the
    /// order to list them; none if the caller lists threads itself.
    pub threads: Vec<CatalogItem>,
    /// Its panels (`host::computer_panels`), or why there are none.
    pub panels: Result<Vec<ExtensionRef>, String>,
    /// What its plugins published (`host::computer_entries`).
    pub entries: Vec<CatalogItem>,
}

/// What a picker or ⌘K lists on chip `device`, from this device's `catalog`
/// and the paired computers' `offers`:
///
/// - This Mac: this device's own entries, nothing of another computer's.
/// - A computer: its threads first, then what of the catalog is its, its
///   panels and its plugins' entries. When its panels can't be had
///   (offline, older), this device's panels stay, as before chips (the
///   caller says why: [`ComputerOffer::panels`]).
/// - All: every computer's threads first, then the whole catalog, then
///   each computer's panels and entries, beside this device's.
pub fn device_catalog(
    mut catalog: Vec<CatalogItem>,
    device: &Device,
    offers: Vec<ComputerOffer>,
) -> Vec<CatalogItem> {
    let mut threads = Vec::new();
    let mut theirs = Vec::new();
    let mut local_panels = false;
    for offer in offers.into_iter().filter(|o| device.lists(&o.server)) {
        threads.extend(offer.threads);
        match offer.panels {
            Ok(panels) => theirs.extend(panels.into_iter().map(super::computer_panel_item)),
            Err(_) => local_panels = true,
        }
        // Beside this device's launchers, not in their place: a chip of
        // its own (or All) tells them apart.
        theirs.extend(offer.entries);
    }
    let is_local_panel =
        |i: &CatalogItem| i.plugin == "hal" && i.entry.reference.starts_with("panel:");
    catalog.retain(|i| {
        device.holds(&i.entry.reference)
            || (local_panels && matches!(device, Device::Computer(_)) && is_local_panel(i))
    });
    threads.retain(|t| !catalog.iter().any(|i| i.entry.reference == t.entry.reference));
    threads.extend(catalog);
    threads.extend(theirs);
    threads
}

/// Where paired computer `server`'s panels and entries are asked for
/// (`host::computer_panels`, `host::computer_entries`): the workspace's
/// thread or project there (`workspace`, any computer's), else the
/// computer itself (`remote:<server>`, its app-wide panels).
pub fn place_on(server: &str, workspace: Option<&str>) -> String {
    workspace
        .filter(|p| server_id(p) == Some(server))
        .map_or_else(|| format!("{}{server}", super::PREFIX), str::to_owned)
}

/// Where "New thread" goes from a picker or ⌘K on chip `device`
/// ([`new_thread_on`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NewThread {
    /// In this project (a local folder or a qualified `remote:` project).
    Project(String),
    /// A chat with no project, on this Mac.
    Projectless,
    /// That computer hasn't shared a project to start one in
    /// ([`notify_unshared`]).
    Unshared,
}

/// Where "New thread" goes on chip `device` when it's neither the
/// workspace's device (`workspace`, asked for only then) nor All: This
/// Mac's, the workspace's `project` if it's here, else a chat with no
/// project; a computer's, the workspace's project if it's there, else the
/// one `project_on` picks ([`computer_project`]). None when it goes where
/// it always has.
pub fn new_thread_on(
    device: &Device,
    workspace: impl FnOnce() -> Device,
    project: Option<&str>,
    project_on: impl FnOnce(&str) -> Option<String>,
) -> Option<NewThread> {
    if *device == Device::All || *device == workspace() {
        return None;
    }
    let project = project.filter(|p| !p.is_empty());
    Some(match device {
        Device::ThisMac => match project {
            Some(p) if !crate::is_remote(p) => NewThread::Project(p.to_owned()),
            _ => NewThread::Projectless,
        },
        Device::Computer(server) => match project {
            Some(p) if server_id(p) == Some(server.as_str()) => NewThread::Project(p.to_owned()),
            _ => project_on(server).map_or(NewThread::Unshared, NewThread::Project),
        },
        Device::All => return None,
    })
}

/// The project a new thread on paired computer `server` goes in when the
/// workspace isn't there: its most recently updated thread's, else the
/// first it shares.
pub fn computer_project(server: &str) -> Option<String> {
    let share = crate::host::remote_threads(server)?;
    let latest =
        (share.threads.iter()).max_by_key(|t| t.summary.updated_at).map(|t| t.project.clone());
    latest.or_else(|| share.projects.first().map(|p| p.id.clone()))
}

/// Say a new thread can't start on that computer: it hasn't shared its
/// projects yet ([`NewThread::Unshared`]).
pub fn notify_unshared() {
    let spec = crate::NotificationSpec {
        key: "new-thread:remote-project-unknown".into(),
        kind: "info".into(),
        title: "Can't start a thread here".into(),
        body: Some("That computer hasn't shared its projects yet.".into()),
        ..Default::default()
    };
    if let Err(err) = crate::host::notify(&spec) {
        crate::host::log(&format!("couldn't notify about remote project: {err}"));
    }
}

/// The row of device chips under a search field: This Mac, each paired
/// computer by its [`super::display_names`] name with its mark, and All.
/// `action` is what clicking a chip sends. None when no computer is paired.
pub fn chips(
    computers: &Computers,
    selected: &Device,
    action: impl Fn(&Device) -> String,
) -> Option<El> {
    let devices = devices(computers.servers());
    if devices.is_empty() {
        return None;
    }
    let chips = devices.into_iter().map(|device| {
        let on = device == *selected;
        let (mark, label) = match &device {
            Device::ThisMac => (Some(this_device_mark()), THIS_COMPUTER.to_owned()),
            Device::Computer(server) => {
                (computers.mark(server), computers.name(server).unwrap_or(server).to_owned())
            }
            Device::All => (None, "All".to_owned()),
        };
        div()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(6.)
            // A mark sits closer to the edge than text does.
            .pl(if mark.is_some() { 4. } else { 8. })
            .pr(8.)
            .py(3.)
            .rounded(crate::ui::MENU_ITEM_RADIUS)
            .text_xs()
            .nowrap()
            .when(on, |d| d.bg("accent-soft").text_color("accent").medium())
            .when(!on, |d| {
                d.text_color("text-muted").hover(|s| s.bg("surface-hover").text_color("text"))
            })
            .on_click(action(&device))
            .children(mark)
            .child(label)
    });
    Some(div().flex_none().flex_row().flex_wrap().items_center().gap(6.).children(chips))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CatalogEntry;

    const MAC_BOOK: &str = "0123456789abcdef";
    const STUDIO: &str = "fedcba9876543210";

    fn item(reference: &str) -> CatalogItem {
        CatalogItem {
            plugin: "hal".into(),
            entry: CatalogEntry { reference: reference.into(), ..Default::default() },
        }
    }

    fn refs(items: &[CatalogItem]) -> Vec<&str> {
        items.iter().map(|i| i.entry.reference.as_str()).collect()
    }

    fn panel(reference: &str) -> ExtensionRef {
        ExtensionRef {
            plugin: "hal.usage".into(),
            plugin_name: "Usage".into(),
            panel: reference.into(),
            title: "Usage".into(),
            icon: "chart".into(),
            summary: String::new(),
            order: 0,
        }
    }

    fn offer(server: &str, panels: Result<Vec<ExtensionRef>, String>) -> ComputerOffer {
        ComputerOffer {
            server: server.into(),
            threads: vec![item(&format!("thread:remote:{server}:t1"))],
            panels,
            entries: vec![item(&format!("remote:{server}:changes:new"))],
        }
    }

    fn local() -> Vec<CatalogItem> {
        vec![
            item("thread:local-1"),
            item("panel:hal.usage/card"),
            item("terminal:3"),
            // A remote thread open here, from a pane.
            item(&format!("thread:remote:{MAC_BOOK}:t9")),
        ]
    }

    fn offers() -> Vec<ComputerOffer> {
        let usage = format!("remote:{MAC_BOOK}:panel:hal.usage/card");
        vec![offer(MAC_BOOK, Ok(vec![panel(&usage)])), offer(STUDIO, Err("offline".into()))]
    }

    #[test]
    fn this_mac_lists_only_this_devices_own() {
        let out = device_catalog(local(), &Device::ThisMac, offers());
        assert_eq!(refs(&out), ["thread:local-1", "panel:hal.usage/card", "terminal:3"]);
    }

    #[test]
    fn a_computer_lists_its_threads_first_and_its_panels_in_place_of_these() {
        let out = device_catalog(local(), &Device::Computer(MAC_BOOK.into()), offers());
        assert_eq!(
            refs(&out),
            [
                "thread:remote:0123456789abcdef:t1",
                "thread:remote:0123456789abcdef:t9",
                "remote:0123456789abcdef:panel:hal.usage/card",
                "remote:0123456789abcdef:changes:new",
            ]
        );
    }

    #[test]
    fn a_computer_without_its_panels_keeps_this_devices_panels() {
        let out = device_catalog(local(), &Device::Computer(STUDIO.into()), offers());
        assert_eq!(
            refs(&out),
            [
                "thread:remote:fedcba9876543210:t1",
                "panel:hal.usage/card",
                "remote:fedcba9876543210:changes:new",
            ]
        );
    }

    #[test]
    fn all_lists_every_device_and_each_thread_once() {
        let mut offers = offers();
        offers[0].threads.push(item(&format!("thread:remote:{MAC_BOOK}:t9")));
        let out = device_catalog(local(), &Device::All, offers);
        assert_eq!(
            refs(&out),
            [
                "thread:remote:0123456789abcdef:t1",
                "thread:remote:fedcba9876543210:t1",
                "thread:local-1",
                "panel:hal.usage/card",
                "terminal:3",
                "thread:remote:0123456789abcdef:t9",
                "remote:0123456789abcdef:panel:hal.usage/card",
                "remote:0123456789abcdef:changes:new",
                "remote:fedcba9876543210:changes:new",
            ]
        );
    }

    #[test]
    fn a_workspace_opens_on_its_device() {
        let paired = |s: &str| s == MAC_BOOK;
        let project = format!("remote:{MAC_BOOK}:/Users/me/app");
        assert_eq!(Device::of_place(Some(&project), paired), Device::Computer(MAC_BOOK.into()));
        assert_eq!(Device::of_place(Some("/Users/me/app"), paired), Device::ThisMac);
        assert_eq!(Device::of_place(None, paired), Device::ThisMac);
        // A forgotten computer's workspace: This Mac.
        let gone = format!("remote:{STUDIO}:/Users/me/site");
        assert_eq!(Device::of_place(Some(&gone), paired), Device::ThisMac);
    }

    #[test]
    fn new_thread_goes_to_the_chip_picked() {
        let app = format!("remote:{MAC_BOOK}:/Users/me/app");
        let on_it = || Device::Computer(MAC_BOOK.into());
        let never = |_: &str| -> Option<String> { unreachable!() };
        // The workspace's own chip, or All: where it always went.
        assert_eq!(new_thread_on(&on_it(), on_it, Some(&app), never), None);
        assert_eq!(new_thread_on(&Device::All, on_it, Some(&app), never), None);
        // This Mac's, in a workspace about the computer's project: a chat
        // with no project; in one about a project here, that project.
        assert_eq!(
            new_thread_on(&Device::ThisMac, on_it, Some(&app), never),
            Some(NewThread::Projectless)
        );
        assert_eq!(
            new_thread_on(&Device::ThisMac, on_it, Some("/Users/me/notes"), never),
            Some(NewThread::Project("/Users/me/notes".into()))
        );
        // A computer's, from a workspace here: the project it picks there,
        // or none shared.
        let site = format!("remote:{MAC_BOOK}:/Users/me/site");
        assert_eq!(
            new_thread_on(&on_it(), || Device::ThisMac, None, |_| Some(site.clone())),
            Some(NewThread::Project(site.clone()))
        );
        assert_eq!(
            new_thread_on(&on_it(), || Device::ThisMac, None, |_| None),
            Some(NewThread::Unshared)
        );
    }

    #[test]
    fn panels_and_entries_are_asked_for_the_workspaces_place_there() {
        let app = format!("remote:{MAC_BOOK}:/Users/me/app");
        assert_eq!(place_on(MAC_BOOK, Some(&app)), app);
        assert_eq!(place_on(STUDIO, Some(&app)), format!("remote:{STUDIO}"));
        assert_eq!(place_on(STUDIO, None), format!("remote:{STUDIO}"));
    }

    #[test]
    fn chips_step_round_and_keys_round_trip() {
        let devices = vec![Device::ThisMac, Device::Computer(MAC_BOOK.into()), Device::All];
        assert_eq!(step(&devices, &Device::ThisMac, false), Device::Computer(MAC_BOOK.into()));
        assert_eq!(step(&devices, &Device::All, false), Device::ThisMac);
        assert_eq!(step(&devices, &Device::ThisMac, true), Device::All);
        assert_eq!(step(&[], &Device::ThisMac, true), Device::ThisMac);
        for d in &devices {
            assert_eq!(Device::from_key(d.key()), *d);
        }
        assert_eq!(effective(&[], &Device::ThisMac), Device::All);
        assert_eq!(effective(&devices, &Device::ThisMac), Device::ThisMac);
    }
}
