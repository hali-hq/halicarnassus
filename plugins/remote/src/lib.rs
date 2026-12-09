//! Settings → Remote (`hal.remote`): one section covering both directions of
//! remote access, in order:
//!
//! 1. **Remote access** ([`access`]): on or off, and how devices reach this Mac
//!    (Tailscale, local network).
//! 2. **Devices that connect here** ([`access`]): "Pair a device" (QR code for
//!    phones, pairing link for another computer), incoming pairing prompts
//!    (with the computer warning), and the unified list of paired phones and
//!    computers.
//! 3. **Computers this Mac connects to** ([`computers`]): pairing with another
//!    computer by link with six-digit comparison, status, counts, rename,
//!    retry, pair again, and forget.
//!
//! Keyboard-first, with no clashes across the three parts:
//! - `Space`: turn remote access on or off
//! - `L`: turn local network access on or off
//! - `T`: set up `tailscale serve` again (when shown)
//! - `P`: pair a device (QR + link)
//! - `C`: copy the active pairing link
//! - `Y` / `D`: allow or deny an incoming device asking to pair
//! - `A`: add a computer (paste a pairing link)
//! - `M` / `N`: match / doesn't match outgoing pairing digits
//! - `↑` / `↓`: pick a paired device or computer across both lists
//! - `E`: rename picked computer
//! - `R`: retry picked offline computer
//! - `G`: pair picked computer again
//! - `⌫`: forget picked device or computer
//! - `Enter`: confirm forget (or submit an open input)
//! - `Esc`: cancel the innermost open confirmation, form, QR offer, or pairing

mod access;
mod computers;

use hal_sdk::host::{RemoteComputer, RemoteComputerState, RemoteDevice};
use hal_sdk::interests::{Interest, Topic};
use hal_sdk::*;

/// The unified Remote Settings section panel name (`hal.remote/settings`).
pub(crate) const SETTINGS: &str = "settings";

/// Base view keys claimed while Settings → Remote has focus. Every action has
/// its own key so nothing clashes across the three parts of the page.
const BASE_KEYS: [&str; 15] =
    ["space", "l", "t", "p", "c", "y", "d", "a", "m", "n", "up", "down", "e", "r", "g"];

/// Which list row currently has keyboard selection across the two lists on the
/// page ("Devices that connect here" above "Computers this Mac connects to").
#[derive(Clone, Debug, PartialEq, Eq)]
enum Picked {
    Device(String),
    Computer(String),
}

impl Picked {
    fn node_id(&self) -> String {
        match self {
            Self::Device(id) => access::device_row_id(id),
            Self::Computer(id) => computers::card_id(id),
        }
    }

    fn device_id(&self) -> Option<&str> {
        match self {
            Self::Device(id) => Some(id.as_str()),
            Self::Computer(_) => None,
        }
    }

    fn computer_id(&self) -> Option<&str> {
        match self {
            Self::Computer(id) => Some(id.as_str()),
            Self::Device(_) => None,
        }
    }
}

/// What pressing Escape at view level closes first.
#[derive(Clone, Debug, PartialEq, Eq)]
enum EscapeTarget {
    ConfirmForget,
    Adding,
    Renaming,
    DeviceOffer,
    ComputerPairing(String),
    None,
}

#[derive(Default)]
struct Remote {
    /// Last rendered view id, for returning keyboard focus from inputs.
    view_id: Option<u64>,
    /// Unified keyboard selection across paired devices and paired computers.
    picked: Option<Picked>,
    /// Last `(view_id, setting)` pair scrolled into view so opening a deep link
    /// reveals its section once without re-scrolling on subsequent renders.
    scrolled_setting: Option<(u64, String)>,
    access: access::Access,
    computers: computers::Computers,
}

/// View keys claimed for the current page state. `enter` is claimed only while
/// confirming forget, and `escape` only while a prompt, form, or pairing card
/// is active so `Esc` still closes Settings when idle.
fn view_keys(has_cancelable: bool, confirming_forget: bool) -> Vec<String> {
    let mut keys: Vec<String> = BASE_KEYS.iter().map(|k| (*k).to_owned()).collect();
    keys.push("backspace".to_owned());
    if confirming_forget {
        keys.push("enter".to_owned());
    }
    if has_cancelable {
        keys.push("escape".to_owned());
    }
    keys
}

/// Move unified keyboard selection across `devices` followed by `paired`.
fn step_picked(
    devices: &[RemoteDevice],
    paired: &[RemoteComputer],
    current: Option<&Picked>,
    forward: bool,
) -> Option<Picked> {
    let items: Vec<Picked> = devices
        .iter()
        .map(|d| Picked::Device(d.id.clone()))
        .chain(paired.iter().map(|c| Picked::Computer(c.id.clone())))
        .collect();
    if items.is_empty() {
        return None;
    }
    let idx = current.and_then(|p| items.iter().position(|item| item == p));
    let next = match (idx, forward) {
        (None, true) => 0,
        (None, false) => items.len() - 1,
        (Some(i), true) => (i + 1).min(items.len() - 1),
        (Some(i), false) => i.saturating_sub(1),
    };
    Some(items[next].clone())
}

/// Which item `⌫` targets: the picked device or computer, or the sole paired
/// computer when nothing is picked and no incoming devices are listed (forgetting
/// a computer only opens inline confirmation; revoking an incoming device is
/// immediate and always requires an explicit pick).
fn forget_target(
    devices: &[RemoteDevice],
    paired: &[RemoteComputer],
    picked: Option<&Picked>,
) -> Option<Picked> {
    match picked {
        Some(Picked::Device(id)) if devices.iter().any(|d| d.id == *id) => {
            Some(Picked::Device(id.clone()))
        }
        Some(Picked::Computer(id)) if paired.iter().any(|c| c.id == *id) => {
            Some(Picked::Computer(id.clone()))
        }
        Some(_) => None,
        None => match (devices, paired) {
            ([], [only]) => Some(Picked::Computer(only.id.clone())),
            _ => None,
        },
    }
}

/// Which paired computer a computer-only shortcut (`E`, `R`, `G`) targets:
/// the picked computer, or the sole paired computer when nothing is picked.
/// Never acts on a computer while an incoming device is explicitly picked.
fn computer_target<'a>(
    paired: &'a [RemoteComputer],
    picked: Option<&Picked>,
) -> Option<&'a RemoteComputer> {
    match picked {
        Some(Picked::Computer(id)) => paired.iter().find(|c| c.id == *id),
        Some(Picked::Device(_)) => None,
        None => (paired.len() == 1).then(|| &paired[0]),
    }
}

/// Node id to reveal when Settings opens directly at a highlighted setting id.
fn scroll_target_for_setting(setting: &str) -> Option<&'static str> {
    match setting {
        "devices" => Some(access::DEVICES_SECTION_ID),
        "computers" | "add-computer" => Some(computers::SECTION_ID),
        _ => None,
    }
}

impl Remote {
    fn escape_target(&self) -> EscapeTarget {
        if self.computers.is_confirming_forget() {
            EscapeTarget::ConfirmForget
        } else if self.computers.is_adding() {
            EscapeTarget::Adding
        } else if self.computers.is_renaming() {
            EscapeTarget::Renaming
        } else if self.access.is_showing_offer() {
            EscapeTarget::DeviceOffer
        } else if let Some(id) = self.computers.first_shown_pairing() {
            EscapeTarget::ComputerPairing(id)
        } else {
            EscapeTarget::None
        }
    }

    fn prune_picked(&mut self, devices: &[RemoteDevice], paired: &[RemoteComputer]) {
        let valid = match &self.picked {
            Some(Picked::Device(id)) => devices.iter().any(|d| d.id == *id),
            Some(Picked::Computer(id)) => paired.iter().any(|c| c.id == *id),
            None => true,
        };
        if !valid {
            self.picked = None;
        }
    }

    fn open_self() {
        open_settings(Some(&format!("hal.remote/{SETTINGS}")));
    }

    fn handle_view_key(&mut self, key: &str) {
        match key {
            "space" => self.access.toggle(),
            "l" => self.access.toggle_lan(),
            "t" if self.access.is_showing_ts_retry() => self.access.setup_serve(),
            "p" if access::can_pair(&host::remote_status()) => self.access.pair(),
            "c" if self.access.is_showing_offer() => self.access.copy_link(),
            "y" | "d" => self.access.answer_shown(key == "y"),
            "a" => self.computers.open_add(computers::Adding::New, 30),
            "m" | "n" => self.computers.confirm_first_digits(key == "m"),
            "enter" => self.computers.confirm_pending_forget(),
            "escape" => match self.escape_target() {
                EscapeTarget::ConfirmForget => self.computers.cancel_forget(),
                EscapeTarget::Adding => self.computers.cancel_add(self.view_id),
                EscapeTarget::Renaming => self.computers.cancel_rename(self.view_id),
                EscapeTarget::DeviceOffer => self.access.cancel_pairing(),
                EscapeTarget::ComputerPairing(id) => self.computers.cancel_pairing(id),
                EscapeTarget::None => {}
            },
            "down" | "up" => {
                let devices = host::remote_status().devices;
                let paired = computers::paired_computers();
                if let Some(next) =
                    step_picked(&devices, &paired, self.picked.as_ref(), key == "down")
                {
                    host::scroll_to_node(&next.node_id());
                    self.picked = Some(next);
                }
            }
            "e" => {
                let paired = computers::paired_computers();
                if let Some(c) = computer_target(&paired, self.picked.as_ref()) {
                    self.computers.start_rename(c);
                }
            }
            "r" => {
                let paired = computers::paired_computers();
                if let Some(c) = computer_target(&paired, self.picked.as_ref())
                    && c.state == RemoteComputerState::Offline
                {
                    self.computers.retry(c.id.clone());
                }
            }
            "g" => {
                let paired = computers::paired_computers();
                if let Some(c) = computer_target(&paired, self.picked.as_ref())
                    && computers::needs_repair(c)
                {
                    self.computers.open_add(computers::Adding::Repair(c.id.clone()), 30);
                }
            }
            "backspace" => {
                let devices = host::remote_status().devices;
                let paired = computers::paired_computers();
                match forget_target(&devices, &paired, self.picked.as_ref()) {
                    Some(Picked::Device(id)) => self.access.revoke(id),
                    Some(Picked::Computer(id)) => self.computers.ask_forget(id),
                    None => {}
                }
            }
            _ => {}
        }
    }
}

impl Plugin for Remote {
    fn manifest(&self) -> Manifest {
        manifest("hal.remote", "Remote")
            .description(
                "Settings → Remote: remote access over Tailscale or LAN, paired phones and \
                 computers, and computers this device connects to",
            )
            .settings(SETTINGS, "Remote", "globe")
            .setting(
                "remote",
                "Remote access",
                "remote mobile phone computer pair device tailscale local network lan access",
            )
            .setting(
                "devices",
                "Devices that connect here",
                "remote mobile phone computer pair device qr devices revoke forget panels tailscale",
            )
            .setting(
                "computers",
                "Computers this device connects to",
                "remote computer computers server linux headless tailscale paired device mobile phone",
            )
            .setting(
                "add-computer",
                "Add a computer",
                "remote add computer pair link connect server device tailscale",
            )
            .command("toggle", "Turn Remote Access On or Off", None)
            .command_keywords("toggle", &["remote", "mobile", "phone", "computer", "device", "tailscale"])
            .command("pair", "Pair a Device…", None)
            .command_keywords("pair", &["remote", "mobile", "phone", "computer", "pair", "device", "qr", "tailscale"])
            .command("toggle-lan", "Turn Remote Access on the Local Network On or Off", None)
            .command_keywords("toggle-lan", &["remote", "mobile", "phone", "computer", "device", "lan"])
            .command("add-computer", "Add a Computer…", None)
            .command_keywords("add-computer", &["remote", "computer", "pair", "device", "server", "tailscale", "link"])
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // `remote-status`, `remote-access`, and `remote-computers` all live on
        // the `settings` topic.
        interests::subscribe(&[Interest::all(Topic::Settings)]);
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        self.view_id = Some(view.id);
        let info = host::remote_status();
        let access_info = host::remote_access();
        let (pairings, paired) = computers::split_computers(host::remote_computers());
        let now = host::now();

        self.prune_picked(&info.devices, &paired);
        self.access.prepare(&info, now);
        self.computers.reconcile_state(&pairings, &paired);

        let has_cancelable = self.escape_target() != EscapeTarget::None;
        host::set_view_keys(&view_keys(has_cancelable, self.computers.is_confirming_forget()));

        let highlighted = highlighted_setting(view);
        if let Some(setting) = highlighted.as_deref()
            && let Some(target_node) = scroll_target_for_setting(setting)
            && self.scrolled_setting.as_ref().map(|(id, s)| (*id, s.as_str()))
                != Some((view.id, setting))
        {
            self.scrolled_setting = Some((view.id, setting.to_owned()));
            host::scroll_to_node(target_node);
        }

        let picked_device = self.picked.as_ref().and_then(Picked::device_id);
        let picked_computer = self.picked.as_ref().and_then(Picked::computer_id);

        let part1 = self.access.render_remote_access(&info, highlighted.as_deref());
        let part2 = self.access.render_devices_section(
            &info,
            &access_info,
            picked_device,
            highlighted.as_deref(),
            now,
        );
        // The computers that offer their Settings here (an older one doesn't).
        let with_settings: Vec<String> = (paired.iter())
            .filter(|c| computers::settings_pane(&c.id).is_some())
            .map(|c| c.id.clone())
            .collect();
        let part3 = self.computers.render_section(
            &pairings,
            &paired,
            picked_computer,
            highlighted.as_deref(),
            &with_settings,
            now,
        );

        let divider = || div().flex_none().w_full().h(1.).bg("border");

        div()
            .size_full()
            .id("remote-scroll")
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(16.)
            .child(part1)
            .child(divider())
            .child(part2)
            .child(divider())
            .child(part3)
            .child(
                text(format!(
                    "Keys: Space on/off · L local network · T retry Tailscale · P pair a device · \
                     C copy link · Y/D allow/deny · A add a computer · M/N confirm digits · ↑ ↓ \
                     pick · E rename · R retry · G pair again · {} forget · Esc cancel",
                    hal_sdk::util::pretty_keys("backspace")
                ))
                .text_xs()
                .text_color("text-faint"),
            )
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        if let UiEvent::Action(a) = &event
            && let Some((allow, request)) = access::pair_answer(a)
        {
            self.access.answer(request.to_owned(), allow);
            return;
        }
        match event {
            UiEvent::Command(c) if c == "toggle" => {
                self.access.toggle();
                Self::open_self();
            }
            UiEvent::Command(c) if c == "pair" => {
                self.access.pair_from_command();
                Self::open_self();
            }
            UiEvent::Command(c) if c == "toggle-lan" => {
                self.access.toggle_lan();
                Self::open_self();
            }
            UiEvent::Command(c) if c == "add-computer" => {
                // Delay slightly past Settings' own 30 ms `focus-search` timer so
                // the link input receives focus when Settings opens fresh.
                self.computers.open_add(computers::Adding::New, 60);
                Self::open_self();
            }
            UiEvent::Action(a) if a == "toggle" => self.access.toggle(),
            UiEvent::Action(a) if a == "toggle-lan" => self.access.toggle_lan(),
            UiEvent::Action(a) if a == "pair" => self.access.pair(),
            UiEvent::Action(a) if a == "cancel-pair" => self.access.cancel_pairing(),
            UiEvent::Action(a) if a == "copy-link" => self.access.copy_link(),
            UiEvent::Action(a) if a == "setup" => self.access.setup_serve(),
            UiEvent::Action(a) if a.starts_with("revoke:") => {
                self.access.revoke(a.trim_start_matches("revoke:").to_owned());
            }
            UiEvent::Action(a) => {
                self.computers.handle_action(&a, self.view_id);
            }
            UiEvent::InputChanged(s) if computers::Computers::owns_input(&s.id) => {
                self.computers.handle_input(UiEvent::InputChanged(s), self.view_id);
            }
            UiEvent::InputSubmit(s) if computers::Computers::owns_input(&s.id) => {
                self.computers.handle_input(UiEvent::InputSubmit(s), self.view_id);
            }
            UiEvent::InputKey((s, key)) if computers::Computers::owns_input(&s.id) => {
                self.computers.handle_input(UiEvent::InputKey((s, key)), self.view_id);
            }
            UiEvent::InputKey((s, key)) if s.id.is_empty() => self.handle_view_key(&key),
            UiEvent::Timer(token) if self.computers.is_focus_timer(&token) => {
                self.computers.handle_timer(&token);
            }
            // The offered code expired or the deferred-pair settle grace ended:
            // redrawing reconciles it.
            UiEvent::Timer(token)
                if self.access.is_expiry_timer(&token)
                    || self.access.is_pending_pair_timer(&token) => {}
            _ => {}
        }
    }
}

export_plugin!(Remote);

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn device(id: &str) -> RemoteDevice {
        RemoteDevice {
            id: id.into(),
            name: format!("device-{id}"),
            paired_at: 1000,
            last_seen: None,
            connected: false,
        }
    }

    fn computer(id: &str, state: RemoteComputerState) -> RemoteComputer {
        RemoteComputer {
            id: id.into(),
            name: format!("server-{id}"),
            initials: None,
            state,
            pairing: false,
            digits: None,
            confirmed: false,
            note: None,
            retrying: false,
            unknown: false,
            projects: 0,
            threads: 0,
            paired_at: Some(1000),
            last_connected: None,
        }
    }

    #[test]
    fn view_keys_have_no_duplicates_and_claim_enter_escape_only_when_needed() {
        let idle = view_keys(false, false);
        let unique: HashSet<&str> = idle.iter().map(String::as_str).collect();
        assert_eq!(unique.len(), idle.len());
        assert!(!idle.iter().any(|k| k == "escape"));
        assert!(!idle.iter().any(|k| k == "enter"));

        let cancelable = view_keys(true, false);
        assert!(cancelable.iter().any(|k| k == "escape"));
        assert!(!cancelable.iter().any(|k| k == "enter"));

        let confirming = view_keys(true, true);
        let unique_all: HashSet<&str> = confirming.iter().map(String::as_str).collect();
        assert_eq!(unique_all.len(), confirming.len());
        assert!(confirming.iter().any(|k| k == "escape"));
        assert!(confirming.iter().any(|k| k == "enter"));
    }

    #[test]
    fn unified_selection_steps_across_devices_and_computers() {
        let empty_d: Vec<RemoteDevice> = Vec::new();
        let empty_c: Vec<RemoteComputer> = Vec::new();
        assert_eq!(step_picked(&empty_d, &empty_c, None, true), None);

        let devices = vec![device("d1"), device("d2")];
        let computers = vec![
            computer("c1", RemoteComputerState::Connected),
            computer("c2", RemoteComputerState::Offline),
        ];

        // Stepping forward moves from d1 -> d2 -> c1 -> c2 and clamps.
        let p = step_picked(&devices, &computers, None, true);
        assert_eq!(p, Some(Picked::Device("d1".into())));
        let p = step_picked(&devices, &computers, p.as_ref(), true);
        assert_eq!(p, Some(Picked::Device("d2".into())));
        let p = step_picked(&devices, &computers, p.as_ref(), true);
        assert_eq!(p, Some(Picked::Computer("c1".into())));
        let p = step_picked(&devices, &computers, p.as_ref(), true);
        assert_eq!(p, Some(Picked::Computer("c2".into())));
        let p = step_picked(&devices, &computers, p.as_ref(), true);
        assert_eq!(p, Some(Picked::Computer("c2".into())));

        // Stepping backward from None starts at the end (c2) and climbs into devices.
        let p = step_picked(&devices, &computers, None, false);
        assert_eq!(p, Some(Picked::Computer("c2".into())));
        let p = step_picked(&devices, &computers, p.as_ref(), false);
        assert_eq!(p, Some(Picked::Computer("c1".into())));
        let p = step_picked(&devices, &computers, p.as_ref(), false);
        assert_eq!(p, Some(Picked::Device("d2".into())));
        let p = step_picked(&devices, &computers, p.as_ref(), false);
        assert_eq!(p, Some(Picked::Device("d1".into())));
    }

    #[test]
    fn forget_and_computer_targets_never_act_on_wrong_list() {
        let one_device = vec![device("d1")];
        let one_computer = vec![computer("c1", RemoteComputerState::Connected)];
        let empty_d: Vec<RemoteDevice> = Vec::new();
        let empty_c: Vec<RemoteComputer> = Vec::new();

        // Sole device on page with nothing picked: Backspace does nothing
        // (revoking a device is immediate, so it requires an explicit pick).
        assert_eq!(forget_target(&one_device, &empty_c, None), None);
        assert_eq!(
            forget_target(&one_device, &empty_c, Some(&Picked::Device("d1".into()))),
            Some(Picked::Device("d1".into()))
        );
        // Sole computer on page: Backspace (opens confirmation) and computer
        // shortcuts target it even before picking.
        assert_eq!(
            forget_target(&empty_d, &one_computer, None),
            Some(Picked::Computer("c1".into()))
        );
        assert_eq!(computer_target(&one_computer, None).map(|c| c.id.as_str()), Some("c1"));

        // One device AND one computer with nothing picked: Backspace requires
        // picking one so the user never forgets the wrong list's item.
        assert_eq!(forget_target(&one_device, &one_computer, None), None);
        // Picking a device blocks computer-only shortcuts (E/R/G) even when
        // there is only one paired computer.
        let picked_dev = Picked::Device("d1".into());
        assert!(computer_target(&one_computer, Some(&picked_dev)).is_none());
        assert_eq!(
            forget_target(&one_device, &one_computer, Some(&picked_dev)),
            Some(Picked::Device("d1".into()))
        );
        // Picking the computer enables both Backspace and computer shortcuts.
        let picked_comp = Picked::Computer("c1".into());
        assert_eq!(
            computer_target(&one_computer, Some(&picked_comp)).map(|c| c.id.as_str()),
            Some("c1")
        );
        assert_eq!(
            forget_target(&one_device, &one_computer, Some(&picked_comp)),
            Some(Picked::Computer("c1".into()))
        );
    }

    #[test]
    fn scroll_targets_map_sub_settings_to_their_sections() {
        assert_eq!(scroll_target_for_setting("remote"), None);
        assert_eq!(scroll_target_for_setting("devices"), Some(access::DEVICES_SECTION_ID));
        assert_eq!(scroll_target_for_setting("computers"), Some(computers::SECTION_ID));
        assert_eq!(scroll_target_for_setting("add-computer"), Some(computers::SECTION_ID));
    }

    #[test]
    fn escape_closes_innermost_prompt_first() {
        let mut ui = Remote::default();
        assert_eq!(ui.escape_target(), EscapeTarget::None);

        ui.computers.set_escape_flags_for_test(None, false, false, Some("p1"));
        assert_eq!(ui.escape_target(), EscapeTarget::ComputerPairing("p1".into()));

        ui.access.set_showing_offer_for_test(true);
        assert_eq!(ui.escape_target(), EscapeTarget::DeviceOffer);

        ui.computers.set_escape_flags_for_test(None, false, true, Some("p1"));
        assert_eq!(ui.escape_target(), EscapeTarget::Renaming);

        ui.computers.set_escape_flags_for_test(None, true, true, Some("p1"));
        assert_eq!(ui.escape_target(), EscapeTarget::Adding);

        ui.computers.set_escape_flags_for_test(Some("c1"), true, true, Some("p1"));
        assert_eq!(ui.escape_target(), EscapeTarget::ConfirmForget);
    }

    #[test]
    fn manifest_exposes_one_remote_section_with_required_keywords() {
        let plugin = Remote::default();
        let m = plugin.manifest();
        assert_eq!(m.settings.len(), 1);
        let section = &m.settings[0];
        assert_eq!(section.panel, SETTINGS);
        assert_eq!(section.title, "Remote");

        let all_keywords: String = section
            .items
            .iter()
            .map(|i| format!("{} {}", i.title, i.keywords))
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        for required in ["remote", "mobile", "phone", "computer", "pair", "device", "tailscale"] {
            assert!(
                all_keywords.contains(required),
                "missing keyword {required:?} in {all_keywords:?}"
            );
        }
    }
}
