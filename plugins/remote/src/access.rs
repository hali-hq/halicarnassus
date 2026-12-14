//! Parts 1 & 2 of Settings → Remote:
//! - **Remote access:** on or off, and how devices reach this Mac (Tailscale,
//!   local network).
//! - **Devices that connect here:** "Pair a device" (QR code for phones,
//!   one-time link for another computer), incoming pairing prompts (with the
//!   computer warning), and the unified list of paired phones and computers.

use hal_sdk::host::{
    RemoteAccessInfo, RemoteAction, RemoteDevice, RemoteInfo, RemotePairingAnswer,
    RemotePairingState,
};
#[cfg(test)]
use hal_sdk::host::{RemoteLan, RemoteTailscale};
use hal_sdk::*;

/// The QR code's scene name.
const QR: &str = "pairing-qr";
/// Node id for Part 1's heading.
pub(crate) const REMOTE_SECTION_ID: &str = "section-remote";
/// Node id for Part 2's heading.
pub(crate) const DEVICES_SECTION_ID: &str = "section-devices";
/// Node id for the QR offer card.
const OFFER_CARD_ID: &str = "device-offer-card";
/// Node id for the incoming pairing prompt card.
const ASKING_CARD_ID: &str = "device-asking-card";
/// How long a deferred ⌘K "Pair a Device…" waits for remote access to come up
/// before giving up quietly (seconds).
const PENDING_PAIR_SECS: u64 = 30;
/// Grace window after arming during which a stale Tailscale `note` from before
/// enabling doesn't drop a deferred `Pair` early while the host re-checks.
const PENDING_PAIR_SETTLE_SECS: u64 = 5;
/// Error shown if a deferred ⌘K "Pair a Device…" settles with no reachable path.
const NO_PAIR_PATH_ERROR: &str =
    "Turn on “Also on this local network” or set up Tailscale to pair.";

/// Armed deferred `Pair` window (`armed_at` .. `until`, unix seconds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingPair {
    armed_at: u64,
    until: u64,
}

/// Decision for a deferred `Pair` request (`Access::pending_pair`) on a render
/// pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingPairStep {
    /// Drop quietly (none pending, already pairing, or deadline elapsed).
    Drop,
    /// Keep waiting with this window.
    Wait(PendingPair),
    /// Remote access is ready: fire `Pair` now and drop the pending window.
    Fire,
    /// Remote access settled with no reachable path: drop early and explain.
    Unreachable,
}

/// View-local state for Parts 1 & 2; pairing and device state itself lives in
/// the host (`host::remote_status()`, `host::remote_access()`).
#[derive(Default)]
pub(crate) struct Access {
    /// Why the last Part 1 action (Remote access on/off, LAN, Tailscale serve)
    /// didn't happen.
    access_error: Option<String>,
    /// Why the last Part 2 action (pairing, copy link, allow/deny, revoke)
    /// didn't happen.
    devices_error: Option<String>,
    /// The code whose expiry a timer is set for (`expires_at`) and the timer's
    /// token, so the QR card goes away when it expires.
    expiry: Option<(u64, String)>,
    /// The id of the incoming pairing prompt last drawn: what Y and D answer,
    /// so a key only answers the prompt the user read, never one that replaced
    /// it since (the host refuses that).
    shown_prompt: Option<String>,
    /// Whether the QR offer card was drawn on the last render, so C and Esc
    /// only act on an offer the user saw.
    showing_offer: bool,
    /// Whether the Tailscale retry button was drawn on the last render, so T
    /// only acts when retrying is available.
    showing_ts_retry: bool,
    /// Armed window for a deferred `Pair` from ⌘K "Pair a Device…" when remote
    /// access had to be turned on first; fires once before `until` as soon as
    /// `can_pair` becomes true, and is dropped after.
    pending_pair: Option<PendingPair>,
    /// One-shot timer token armed for `armed_at + PENDING_PAIR_SETTLE_SECS + 1`
    /// so the view redraws once the grace window ends and reports `Unreachable`
    /// even when nothing else changes.
    pending_pair_timer: Option<String>,
}

/// Parse an incoming pairing prompt button action (`pair-allow:<id>` or
/// `pair-deny:<id>`).
pub(crate) fn pair_answer(action: &str) -> Option<(bool, &str)> {
    if let Some(id) = action.strip_prefix("pair-allow:") {
        Some((true, id))
    } else {
        action.strip_prefix("pair-deny:").map(|id| (false, id))
    }
}

/// Whether a new pairing code can go on offer, as the "Pair a device" button
/// and `P` shortcut require.
pub(crate) fn can_pair(info: &RemoteInfo) -> bool {
    info.enabled
        && (info.tailscale.ready || info.lan.address.is_some())
        && matches!(info.pairing, RemotePairingState::None | RemotePairingState::Used)
}

/// Whether the Tailscale setup retry button should be shown.
pub(crate) fn can_retry_tailscale(info: &RemoteInfo) -> bool {
    let ts = &info.tailscale;
    info.enabled && !ts.busy && !ts.ready && ts.address.is_some()
}

/// Node id for paired device `id`'s row, used with `scroll_to_node`.
pub(crate) fn device_row_id(id: &str) -> String {
    format!("device-{id}")
}

/// Whether paired device `id` paired as a computer.
pub(crate) fn is_computer(access: &RemoteAccessInfo, id: &str) -> bool {
    access.devices.iter().any(|d| d.device == id && d.computer)
}

/// Human-readable label for a paired device's kind.
pub(crate) fn device_kind(computer: bool) -> &'static str {
    if computer { "Computer" } else { "Phone" }
}

/// Status and paired-time metadata line for a paired device row.
pub(crate) fn device_line(device: &RemoteDevice, now: u64) -> String {
    let seen = if device.connected {
        "connected now".to_owned()
    } else {
        match device.last_seen {
            Some(at) => format!("last seen {}", util::ago(at, now)),
            None => "not seen yet".to_owned(),
        }
    };
    format!("{seen} · paired {}", util::ago(device.paired_at, now))
}

/// The QR code as a picture: dark modules on white, with the quiet zone
/// scanners need, whatever the theme.
fn qr_scene(rows: &[String]) -> VectorScene {
    let size = rows.len() as f32 + 8.;
    let mut scene = VectorScene::new(size, size)
        .contain()
        .shape(VectorRect::new(0., 0., size, size).fill(Color::Rgba(0xffff_ffff)));
    for (y, row) in rows.iter().enumerate() {
        // A rect per run of dark modules, not per module.
        let mut x = 0;
        let cells: Vec<bool> = row.chars().map(|c| c == '#').collect();
        while x < cells.len() {
            if !cells[x] {
                x += 1;
                continue;
            }
            let start = x;
            while x < cells.len() && cells[x] {
                x += 1;
            }
            scene = scene.shape(
                VectorRect::new(start as f32 + 4., y as f32 + 4., (x - start) as f32, 1.)
                    .fill(Color::Rgba(0x0000_00ff)),
            );
        }
    }
    scene
}

/// The Tailscale path's lines: (line, color token).
fn tailscale_lines(info: &RemoteInfo) -> Vec<(String, &'static str)> {
    let ts = &info.tailscale;
    let mut lines = Vec::new();
    match &ts.address {
        Some(address) if ts.ready => {
            lines.push((format!("Devices on your tailnet reach it at {address}"), "text"));
        }
        _ if ts.busy => lines.push(("Setting up tailscale serve…".into(), "text-muted")),
        _ => match &ts.note {
            Some(why) => lines.push((format!("Unavailable: {why}"), "text-muted")),
            None => lines.push(("Starting…".into(), "text-muted")),
        },
    }
    lines
}

/// The local-network path's lines: (line, color token).
fn lan_lines(info: &RemoteInfo) -> Vec<(String, &'static str)> {
    let lan = &info.lan;
    let mut lines = Vec::new();
    if !lan.on {
        return lines;
    }
    match (&lan.address, &lan.error) {
        (_, Some(err)) => lines.push((err.clone(), "warning")),
        (Some(address), None) if lan.ready => {
            lines.push((format!("Devices on this network reach it at {address}"), "text"));
        }
        _ => lines.push(("Starting…".into(), "text-muted")),
    }
    lines.push((lan_note(hal_sdk::util::host_os()).into(), "text-faint"));
    lines
}

/// Who can reach the local network's path, and what the system's firewall
/// asks (on Windows, Cancel blocks it without a word).
fn lan_note(os: &str) -> &'static str {
    if os == "windows" {
        "Anyone on this network can reach the pairing handshake, but can't get in without \
         pairing. Windows asks whether Halicarnassus may use this network: choose Allow. If \
         you chose Cancel, or no phone connects, an administrator can allow Halicarnassus in \
         Windows Firewall, or use Tailscale."
    } else {
        "Anyone on this network can reach the pairing handshake, but can't get in without \
         pairing. If a system prompt asks about incoming connections, allow them."
    }
}

fn status_dot(color: &str) -> El {
    div().flex_none().size(8.).rounded_full().bg(color)
}

/// Pure decision for a deferred `Pair` from ⌘K "Pair a Device…":
/// - fires only while `now < pending.until` and `can_pair(info)` is true;
/// - drops quietly once `now >= pending.until` or another pairing is active;
/// - after [`PENDING_PAIR_SETTLE_SECS`] (so a stale Tailscale note from before
///   enabling doesn't cut off re-checking on the first frame), drops early with
///   [`PendingPairStep::Unreachable`] once remote access is enabled and settled
///   with neither Tailscale nor LAN reachable.
fn resolve_pending_pair(
    pending: Option<PendingPair>,
    info: &RemoteInfo,
    now: u64,
) -> PendingPairStep {
    let Some(pending) = pending else {
        return PendingPairStep::Drop;
    };
    if matches!(info.pairing, RemotePairingState::Offered(_) | RemotePairingState::Asking(_)) {
        return PendingPairStep::Drop;
    }
    if now >= pending.until {
        return PendingPairStep::Drop;
    }
    if can_pair(info) {
        return PendingPairStep::Fire;
    }
    let settled = now >= pending.armed_at.saturating_add(PENDING_PAIR_SETTLE_SECS);
    let ts_settled_down =
        !info.tailscale.busy && !info.tailscale.ready && info.tailscale.note.is_some();
    let lan_settled_down = info.lan.address.is_none() && (!info.lan.on || info.lan.error.is_some());
    if settled && info.enabled && ts_settled_down && lan_settled_down {
        return PendingPairStep::Unreachable;
    }
    PendingPairStep::Wait(pending)
}

/// Empty-state copy for Part 2 ("Devices that connect here").
fn empty_devices_text(enabled: bool) -> &'static str {
    if enabled {
        "None yet."
    } else {
        "None yet. Turn “Let devices connect” on to pair a phone or computer."
    }
}

impl Access {
    fn act_access(&mut self, action: &RemoteAction) {
        self.access_error = host::remote(action).err();
    }

    fn act_devices(&mut self, action: &RemoteAction) {
        self.devices_error = host::remote(action).err();
    }

    pub(crate) fn toggle(&mut self) {
        let on = !host::remote_status().enabled;
        if !on {
            self.pending_pair = None;
            self.pending_pair_timer = None;
        }
        self.act_access(&RemoteAction::Enable(on));
    }

    pub(crate) fn toggle_lan(&mut self) {
        let info = host::remote_status();
        if !info.enabled {
            self.access_error = Some("Turn “Let devices connect” on first.".into());
            return;
        }
        self.act_access(&RemoteAction::EnableLan(!info.lan.on));
    }

    pub(crate) fn pair(&mut self) {
        self.pending_pair = None;
        self.pending_pair_timer = None;
        self.act_devices(&RemoteAction::Pair);
    }

    /// Invoked by ⌘K "Pair a Device…": if remote access is off, turn it on and
    /// defer `Pair` until `can_pair` becomes true (bounded by
    /// [`PENDING_PAIR_SECS`] so it can never fire unexpectedly later). Only
    /// arms the window when `Enable(true)` succeeds.
    pub(crate) fn pair_from_command(&mut self) {
        let info = host::remote_status();
        if matches!(info.pairing, RemotePairingState::Offered(_) | RemotePairingState::Asking(_)) {
            self.pending_pair = None;
            self.pending_pair_timer = None;
            return;
        }
        if can_pair(&info) {
            self.pair();
            return;
        }
        if !info.enabled {
            match host::remote(&RemoteAction::Enable(true)) {
                Ok(()) => {
                    self.access_error = None;
                    self.devices_error = None;
                    let armed_at = host::now();
                    self.pending_pair = Some(PendingPair {
                        armed_at,
                        until: armed_at.saturating_add(PENDING_PAIR_SECS),
                    });
                    let token = timer_token("pair-settle");
                    host::set_timer(
                        u32::try_from((PENDING_PAIR_SETTLE_SECS + 1) * 1000).unwrap_or(u32::MAX),
                        &token,
                    );
                    self.pending_pair_timer = Some(token);
                }
                Err(err) => {
                    self.pending_pair = None;
                    self.pending_pair_timer = None;
                    self.access_error = Some(err);
                }
            }
            return;
        }
        // Already enabled, but neither Tailscale nor LAN is ready: let the
        // host report why instead of waiting indefinitely.
        self.pair();
    }

    pub(crate) fn cancel_pairing(&mut self) {
        self.pending_pair = None;
        self.pending_pair_timer = None;
        self.act_devices(&RemoteAction::CancelPairing);
    }

    pub(crate) fn copy_link(&mut self) {
        self.act_devices(&RemoteAction::CopyPairingLink);
    }

    pub(crate) fn setup_serve(&mut self) {
        self.act_access(&RemoteAction::SetupServe);
    }

    pub(crate) fn revoke(&mut self, id: String) {
        self.act_devices(&RemoteAction::Revoke(id));
    }

    pub(crate) fn answer_shown(&mut self, allow: bool) {
        if let Some(request) = self.shown_prompt.clone() {
            self.answer(request, allow);
        }
    }

    pub(crate) fn answer(&mut self, request: String, allow: bool) {
        self.act_devices(&RemoteAction::AnswerPairing(RemotePairingAnswer { request, allow }));
    }

    pub(crate) fn is_showing_offer(&self) -> bool {
        self.showing_offer
    }

    #[cfg(test)]
    pub(crate) fn set_showing_offer_for_test(&mut self, on: bool) {
        self.showing_offer = on;
    }

    pub(crate) fn is_showing_ts_retry(&self) -> bool {
        self.showing_ts_retry
    }

    pub(crate) fn is_expiry_timer(&self, token: &str) -> bool {
        self.expiry.as_ref().is_some_and(|(_, t)| t == token)
    }

    pub(crate) fn is_pending_pair_timer(&self, token: &str) -> bool {
        self.pending_pair_timer.as_deref() == Some(token)
    }

    /// Reconcile timers, deferred pairing, and drawn-prompt tracking before
    /// building the view.
    pub(crate) fn prepare(&mut self, info: &RemoteInfo, now: u64) {
        if self.devices_error.as_deref() == Some(NO_PAIR_PATH_ERROR) && can_pair(info) {
            self.devices_error = None;
        }
        match resolve_pending_pair(self.pending_pair, info, now) {
            PendingPairStep::Drop => {
                self.pending_pair = None;
                self.pending_pair_timer = None;
            }
            PendingPairStep::Wait(window) => self.pending_pair = Some(window),
            PendingPairStep::Fire => {
                self.pending_pair = None;
                self.pending_pair_timer = None;
                self.act_devices(&RemoteAction::Pair);
            }
            PendingPairStep::Unreachable => {
                self.pending_pair = None;
                self.pending_pair_timer = None;
                self.devices_error = Some(NO_PAIR_PATH_ERROR.into());
            }
        }

        // Redraw once the offered pairing code expires (nothing else announces it).
        if let RemotePairingState::Offered(offer) = &info.pairing {
            if self.expiry.as_ref().map(|(at, _)| *at) != Some(offer.expires_at) {
                let left = offer.expires_at.saturating_sub(now) + 1;
                let token = timer_token("expiry");
                host::set_timer(u32::try_from(left * 1000).unwrap_or(u32::MAX), &token);
                self.expiry = Some((offer.expires_at, token));
            }
            if !self.showing_offer {
                host::scroll_to_node(OFFER_CARD_ID);
            }
            self.showing_offer = true;
        } else {
            if self.showing_offer {
                host::clear_vector_scene(QR);
            }
            self.showing_offer = false;
            self.expiry = None;
        }

        let next_prompt = match &info.pairing {
            RemotePairingState::Asking(Some(request)) => Some(request.id.clone()),
            _ => None,
        };
        if next_prompt.is_some() && next_prompt != self.shown_prompt {
            host::scroll_to_node(ASKING_CARD_ID);
        }
        self.shown_prompt = next_prompt;
        self.showing_ts_retry = can_retry_tailscale(info);
    }

    /// Render Part 1: Remote access (on/off, Tailscale, local network).
    pub(crate) fn render_remote_access(&self, info: &RemoteInfo, highlighted: Option<&str>) -> El {
        let intro = text(
            "Let the Halicarnassus app on your phone, or another computer running Halicarnassus, \
             reach this device's projects and threads over Tailscale or this local network.",
        )
        .text_sm()
        .text_color("text-muted");
        let switch = ui::toggle("Let devices connect", info.enabled, "toggle").tooltip("Space");
        let lines = |lines: Vec<(String, &'static str)>| {
            div().flex_col().gap(4.).children(
                lines.into_iter().map(|(line, color)| text(line).text_sm().text_color(color)),
            )
        };
        let paths = info.enabled.then(|| {
            let retry = can_retry_tailscale(info)
                .then(|| button("Set up tailscale serve again").on_click("setup").tooltip("T"));
            div()
                .flex_col()
                .gap(10.)
                .child(
                    div()
                        .flex_col()
                        .gap(4.)
                        .child(text("Over Tailscale").text_sm().semibold())
                        .child(lines(tailscale_lines(info)))
                        .when_some(retry, |d, b| d.child(div().flex_row().child(b))),
                )
                .child(
                    div()
                        .flex_col()
                        .gap(4.)
                        .child(
                            ui::toggle("Also on this local network", info.lan.on, "toggle-lan")
                                .tooltip("L"),
                        )
                        .child(lines(lan_lines(info))),
                )
        });
        let error = info.error.clone().filter(|_| info.enabled);

        div()
            .id(REMOTE_SECTION_ID)
            .flex_col()
            .gap(10.)
            .child(settings_heading("Remote access", highlighted == Some("remote")))
            .child(intro)
            .child(switch)
            .when_some(paths, El::child)
            .when_some(error, |d, e| d.child(text(e).text_sm().text_color("danger")))
            .when_some(self.access_error.clone(), |d, e| {
                d.child(text(e).text_sm().text_color("danger"))
            })
    }

    /// Render Part 2: Devices that connect here (Pair a device, QR/link card,
    /// incoming pairing prompt, and the list of paired phones and computers).
    pub(crate) fn render_devices_section(
        &self,
        info: &RemoteInfo,
        access: &RemoteAccessInfo,
        picked_device: Option<&str>,
        highlighted: Option<&str>,
        now: u64,
    ) -> El {
        let request_card = match &info.pairing {
            RemotePairingState::Asking(Some(request)) => {
                Some(render_asking_card(request, access.asking_computer))
            }
            _ => None,
        };
        let offer_card = match &info.pairing {
            RemotePairingState::Offered(offer) => Some(render_offer_card(offer, now)),
            _ => None,
        };
        let pair_button =
            can_pair(info).then(|| primary_button("Pair a device").on_click("pair").tooltip("P"));
        let list = if info.devices.is_empty() {
            div().child(text(empty_devices_text(info.enabled)).text_sm().text_color("text-faint"))
        } else {
            div().flex_col().gap(8.).children(info.devices.iter().map(|device| {
                render_device_row(
                    device,
                    is_computer(access, &device.id),
                    picked_device == Some(device.id.as_str()),
                    now,
                )
            }))
        };

        div()
            .id(DEVICES_SECTION_ID)
            .flex_col()
            .gap(10.)
            .child(settings_heading("Devices that connect here", highlighted == Some("devices")))
            .when(matches!(info.pairing, RemotePairingState::Used), |d| {
                d.child(
                    text("That pairing code was used. Pair a device again for a new one.")
                        .text_sm()
                        .text_color("text-muted"),
                )
            })
            .when_some(pair_button, |d, b| d.child(div().flex_row().child(b)))
            .when_some(request_card, El::child)
            .when_some(offer_card, El::child)
            .when_some(self.devices_error.clone(), |d, e| {
                d.child(text(e).text_sm().text_color("danger"))
            })
            .child(list)
    }
}

fn render_asking_card(request: &host::RemotePairRequest, asking_computer: bool) -> El {
    let warning = asking_computer.then(|| {
        text(
            "That computer will be able to use threads and panels on this device. \
             To revoke access, forget the computer here.",
        )
        .text_sm()
        .text_color("warning")
    });
    div()
        .id(ASKING_CARD_ID)
        .flex_col()
        .gap(8.)
        .p(12.)
        .rounded(ui::CARD_RADIUS)
        .bg("surface")
        .border_1()
        .border_color("accent")
        .child(text(format!("Pair “{}”?", request.name)).semibold())
        .child(
            text(if asking_computer {
                "Allow it only if the other computer shows these same digits:"
            } else {
                "Allow it only if the phone shows these same digits:"
            })
            .text_sm()
            .text_color("text-muted"),
        )
        .child(text(request.code.clone()).text_xl().semibold().mono())
        .when_some(warning, El::child)
        .child(
            div()
                .flex_row()
                .flex_wrap()
                .gap(8.)
                .child(
                    primary_button("Allow")
                        .on_click(action("pair-allow", &request.id))
                        .tooltip("Y"),
                )
                .child(button("Deny").on_click(action("pair-deny", &request.id)).tooltip("D")),
        )
}

fn render_offer_card(pairing: &host::RemotePairing, now: u64) -> El {
    div()
        .id(OFFER_CARD_ID)
        .flex_col()
        .gap(8.)
        .p(12.)
        .rounded(ui::CARD_RADIUS)
        .bg("surface")
        .border_1()
        .border_color("border")
        .child(
            text(
                "Scan with the Halicarnassus app, or paste the link in another computer's \
                 Settings → Remote",
            )
            .text_sm()
            .semibold(),
        )
        .when_some(pairing.qr.as_ref(), |d, qr| {
            d.child(div().w(220.).h(220.).child(vector(QR, &qr_scene(qr)).size_full()))
        })
        .child(
            text(format!(
                "It works once, for {}.",
                util::ago(now, pairing.expires_at).trim_end_matches(" ago")
            ))
            .text_xs()
            .text_color("text-faint"),
        )
        .when_some(pairing.link.clone(), |d, link| {
            d.child(text(link).text_xs().mono().text_color("text-faint"))
        })
        .child(
            div()
                .flex_row()
                .flex_wrap()
                .gap(8.)
                .child(button("Copy link").on_click("copy-link").tooltip("C"))
                .child(ghost_button("Cancel").on_click("cancel-pair").tooltip("Esc")),
        )
}

fn render_device_row(device: &RemoteDevice, computer: bool, picked: bool, now: u64) -> El {
    let dot = if device.connected { "success" } else { "text-faint" };
    let seen = if device.connected {
        "success"
    } else if picked {
        "text-muted"
    } else {
        "text-faint"
    };
    let forget = ghost_button("Forget")
        .flex_none()
        .tooltip(hal_sdk::util::pretty_keys("backspace"))
        .on_click(action("revoke", &device.id));
    div()
        .id(device_row_id(&device.id))
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(10.)
        .px(12.)
        .py(8.)
        .rounded(ui::CARD_RADIUS)
        .bg(if picked { "selection" } else { "surface" })
        .border_1()
        .border_color(if picked { "accent" } else { "border" })
        .child(
            div()
                .flex_col()
                .gap(3.)
                .w(240.)
                .grow(1.)
                .shrink(1.)
                .min_w(180.)
                .child(
                    div()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(6.)
                        .child(
                            div()
                                .flex_row()
                                .items_center()
                                .gap(8.)
                                .min_w_0()
                                .child(status_dot(dot))
                                .child(text(device.name.clone()).text_sm().semibold().truncate()),
                        )
                        .child(ui::badge(device_kind(computer))),
                )
                .child(text(device_line(device, now)).text_xs().text_color(seen)),
        )
        .child(forget)
}

#[cfg(test)]
mod tests {
    #[test]
    fn windows_explains_its_firewall() {
        let windows = super::lan_note("windows");
        assert!(windows.contains("may use this network: choose Allow."));
        assert!(windows.contains("If you chose Cancel") && windows.contains("Windows Firewall"));
        assert!(super::lan_note("macos").contains("allow them"));
    }

    use super::*;

    fn info() -> RemoteInfo {
        RemoteInfo {
            enabled: true,
            error: None,
            tailscale: RemoteTailscale {
                ready: true,
                address: Some("mac.tail1.ts.net:47443".into()),
                busy: false,
                note: None,
            },
            lan: RemoteLan {
                on: true,
                ready: true,
                address: Some("192.168.1.20:47442".into()),
                error: None,
            },
            pairing: RemotePairingState::None,
            devices: Vec::new(),
        }
    }

    #[test]
    fn says_how_each_path_reaches_this_mac() {
        let info = info();
        assert_eq!(
            tailscale_lines(&info)[0].0,
            "Devices on your tailnet reach it at mac.tail1.ts.net:47443"
        );
        let lan = lan_lines(&info);
        assert_eq!(lan[0].0, "Devices on this network reach it at 192.168.1.20:47442");
        assert!(lan[1].0.contains("can't get in without pairing"));
        // Tailscale missing: unavailable, saying why, and pairing still works
        // over the local network.
        let missing = RemoteInfo {
            tailscale: RemoteTailscale {
                ready: false,
                address: None,
                busy: false,
                note: Some("Tailscale isn't installed".into()),
            },
            ..info.clone()
        };
        assert_eq!(tailscale_lines(&missing)[0].0, "Unavailable: Tailscale isn't installed");
        assert!(can_pair(&missing));
        assert!(!can_retry_tailscale(&missing));
        // Tailscale has an address but serve isn't ready: retry is available.
        let needs_serve = RemoteInfo {
            tailscale: RemoteTailscale {
                ready: false,
                address: Some("mac.tail1.ts.net:47443".into()),
                busy: false,
                note: Some("serve failed".into()),
            },
            ..info.clone()
        };
        assert!(can_retry_tailscale(&needs_serve));
        // Starting, with nothing to say yet: not "unavailable".
        let starting = RemoteInfo {
            tailscale: RemoteTailscale { note: None, ..missing.tailscale.clone() },
            ..missing.clone()
        };
        assert_eq!(tailscale_lines(&starting)[0].0, "Starting…");
        // Pairing over the local network needs its address, listening or not.
        let no_lan_address = RemoteInfo {
            lan: RemoteLan { address: None, ..missing.lan.clone() },
            ..missing.clone()
        };
        assert!(!can_pair(&no_lan_address));
        // Neither path: no pairing.
        let neither = RemoteInfo {
            lan: RemoteLan { on: false, ready: false, address: None, error: None },
            ..missing
        };
        assert!(lan_lines(&neither).is_empty());
        assert!(!can_pair(&neither));
        let no_address = RemoteInfo {
            lan: RemoteLan { error: Some("no private address".into()), ..info.lan.clone() },
            ..info
        };
        assert_eq!(lan_lines(&no_address)[0], ("no private address".into(), "warning"));
    }

    #[test]
    fn the_qr_code_draws_runs_on_white() {
        let rows = vec!["## #".to_owned(), "    ".to_owned(), "####".to_owned(), "#  #".to_owned()];
        let scene = qr_scene(&rows);
        // The background, then a rect per run: 2 + 0 + 1 + 2.
        assert_eq!(scene.shapes.len(), 6);
        assert_eq!(scene.width, 12.);
    }

    #[test]
    fn the_prompts_buttons_carry_its_id() {
        assert_eq!(pair_answer(&action("pair-allow", "ab12")), Some((true, "ab12")));
        assert_eq!(pair_answer(&action("pair-deny", "ab12")), Some((false, "ab12")));
        assert_eq!(pair_answer("pair-allow"), None);
        assert_eq!(pair_answer("revoke:ab12"), None);
    }

    #[test]
    fn device_kind_and_lines_distinguish_phones_and_computers() {
        assert_eq!(device_kind(false), "Phone");
        assert_eq!(device_kind(true), "Computer");

        let device = RemoteDevice {
            id: "d".into(),
            name: "Pixel".into(),
            paired_at: 0,
            last_seen: Some(1000 - 120),
            connected: false,
        };
        assert_eq!(device_line(&device, 1000), "last seen 2 min ago · paired 16 min ago");
        let on = RemoteDevice { connected: true, ..device };
        assert_eq!(device_line(&on, 1000), "connected now · paired 16 min ago");
    }

    #[test]
    fn empty_devices_text_guides_user_when_remote_access_is_off() {
        assert_eq!(empty_devices_text(true), "None yet.");
        assert_eq!(
            empty_devices_text(false),
            "None yet. Turn “Let devices connect” on to pair a phone or computer."
        );
    }

    #[test]
    fn pending_pair_fires_before_deadline_and_drops_when_expired_or_settled_unreachable() {
        let ready = info();
        let armed_at = 1_000;
        let window = PendingPair { armed_at, until: armed_at + PENDING_PAIR_SECS };
        let after_settle = armed_at + PENDING_PAIR_SETTLE_SECS;

        // Nothing pending -> Drop.
        assert_eq!(resolve_pending_pair(None, &ready, armed_at), PendingPairStep::Drop);

        // Ready right away (even inside the settle grace window) -> Fire.
        assert_eq!(resolve_pending_pair(Some(window), &ready, armed_at), PendingPairStep::Fire);
        assert_eq!(
            resolve_pending_pair(Some(window), &ready, after_settle + 5),
            PendingPairStep::Fire
        );

        // At or past deadline, even if Tailscale is now ready -> Drop without firing.
        assert_eq!(resolve_pending_pair(Some(window), &ready, window.until), PendingPairStep::Drop);
        assert_eq!(
            resolve_pending_pair(Some(window), &ready, window.until + 3_600),
            PendingPairStep::Drop
        );

        // Still turning on (enabled not flipped yet) -> Wait.
        let still_off = RemoteInfo { enabled: false, ..ready.clone() };
        assert_eq!(
            resolve_pending_pair(Some(window), &still_off, after_settle),
            PendingPairStep::Wait(window)
        );

        // Enabled and Tailscale still busy -> Wait even after the settle window.
        let ts_busy = RemoteInfo {
            tailscale: RemoteTailscale { ready: false, address: None, busy: true, note: None },
            lan: RemoteLan { on: false, ready: false, address: None, error: None },
            ..ready.clone()
        };
        assert_eq!(
            resolve_pending_pair(Some(window), &ts_busy, after_settle + 2),
            PendingPairStep::Wait(window)
        );

        // Stale Tailscale note + LAN off inside the initial 5 s grace window -> Wait
        // (host may still be re-checking after an earlier Tailscale failure).
        let unreachable = RemoteInfo {
            tailscale: RemoteTailscale {
                ready: false,
                address: None,
                busy: false,
                note: Some("Tailscale isn't installed".into()),
            },
            lan: RemoteLan { on: false, ready: false, address: None, error: None },
            ..ready.clone()
        };
        assert_eq!(
            resolve_pending_pair(Some(window), &unreachable, armed_at),
            PendingPairStep::Wait(window)
        );
        assert_eq!(
            resolve_pending_pair(Some(window), &unreachable, after_settle - 1),
            PendingPairStep::Wait(window)
        );
        // Once the grace window passes with no reachable path -> Unreachable early drop.
        assert_eq!(
            resolve_pending_pair(Some(window), &unreachable, after_settle),
            PendingPairStep::Unreachable
        );

        // Settled with no Tailscale, LAN on but still starting (no error yet) -> Wait.
        let lan_starting = RemoteInfo {
            lan: RemoteLan { on: true, ready: false, address: None, error: None },
            ..unreachable.clone()
        };
        assert_eq!(
            resolve_pending_pair(Some(window), &lan_starting, after_settle),
            PendingPairStep::Wait(window)
        );

        // Settled with no Tailscale and LAN failed with an error -> Unreachable.
        let lan_failed = RemoteInfo {
            lan: RemoteLan {
                on: true,
                ready: false,
                address: None,
                error: Some("no private address".into()),
            },
            ..unreachable
        };
        assert_eq!(
            resolve_pending_pair(Some(window), &lan_failed, after_settle),
            PendingPairStep::Unreachable
        );

        // Clearing the no-path error once a path becomes ready (without touching
        // unrelated errors).
        let mut access =
            Access { devices_error: Some(NO_PAIR_PATH_ERROR.into()), ..Access::default() };
        access.prepare(&ready, after_settle);
        assert_eq!(access.devices_error, None);

        let mut other_err =
            Access { devices_error: Some("Other failure".into()), ..Access::default() };
        other_err.prepare(&ready, after_settle);
        assert_eq!(other_err.devices_error.as_deref(), Some("Other failure"));
    }
}
