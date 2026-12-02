//! Settings → Mobile: remote access for the Halicarnassus phone apps.
//!
//! Turning it on has the host listen for `tailscale serve` and set that up
//! on a port of its own, so phones on the user's tailnet reach this Mac's
//! projects and threads. "Pair a phone" shows a QR code with a one-time code
//! for the app to scan; paired phones and computers are listed, with when
//! they were last seen, and can be forgotten. A computer asking to pair is
//! warned about: once paired it can use this Mac's threads and panels as if
//! its user sat here, until it's forgotten.
//!
//! Keyboard: the commands (⌘K, rebindable) turn it on or off and pair a
//! phone; with the section focused, Space toggles, P pairs, A and D allow
//! or deny a phone asking to pair, ↑/↓ pick a paired device and ⌫ forgets
//! the device picked.

use hal_sdk::host::{
    RemoteAccessInfo, RemoteAction, RemoteDevice, RemoteInfo, RemotePairingAnswer,
    RemotePairingState,
};
#[cfg(test)]
use hal_sdk::host::{RemoteLan, RemoteTailscale};
use hal_sdk::*;

/// The Mobile Settings section panel name.
pub(crate) const SETTINGS: &str = "settings";
/// The QR code's scene.
const QR: &str = "pairing-qr";
/// The keys the section takes while it has the keyboard.
const KEYS: [&str; 8] = ["space", "l", "p", "up", "down", "backspace", "a", "d"];

/// Where pairing stands comes from the host (`remote-info.pairing`): this
/// keeps only what's the view's own.
#[derive(Default)]
pub(crate) struct Mobile {
    /// Why the last thing asked didn't happen.
    error: Option<String>,
    /// The paired phone picked with the keyboard (an index into the list).
    picked: Option<usize>,
    /// The code whose expiry a timer is set for (its `expires-at`) and the
    /// timer's token, so the card goes when it does.
    expiry: Option<(u64, String)>,
    /// The id of the pairing prompt last drawn: what A and D answer, so a
    /// key answers the prompt the user read, never one that replaced it
    /// since (the host refuses that).
    shown: Option<String>,
}

/// The pairing prompt's buttons' actions: "pair-allow:<id>",
/// "pair-deny:<id>". The answer and the prompt's id, from one.
fn pair_answer(action: &str) -> Option<(bool, &str)> {
    if let Some(id) = action.strip_prefix("pair-allow:") {
        Some((true, id))
    } else {
        action.strip_prefix("pair-deny:").map(|id| (false, id))
    }
}

/// Whether a new code can go on offer, as the Pair button can.
fn can_pair(info: &RemoteInfo) -> bool {
    info.enabled
        && (info.tailscale.ready || info.lan.address.is_some())
        && matches!(info.pairing, RemotePairingState::None | RemotePairingState::Used)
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
            lines.push((format!("Phones on your tailnet reach it at {address}"), "text"));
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
            lines.push((format!("Phones on this network reach it at {address}"), "text"));
        }
        _ => lines.push(("Starting…".into(), "text-muted")),
    }
    lines.push((
        "Anyone on this network can reach the pairing handshake, but can't get in without \
         pairing. The first time, macOS may ask whether to accept incoming connections."
            .into(),
        "text-faint",
    ));
    lines
}

/// The node id of paired device `id`'s row, to scroll it into view.
fn device_row_id(id: &str) -> String {
    format!("device-{id}")
}

/// Whether paired device `id` paired as a computer.
fn is_computer(access: &RemoteAccessInfo, id: &str) -> bool {
    access.devices.iter().any(|d| d.device == id && d.computer)
}

fn device_line(device: &RemoteDevice, computer: bool, now: u64) -> String {
    let seen = if device.connected {
        "connected now".to_owned()
    } else {
        match device.last_seen {
            Some(at) => format!("last seen {}", util::ago(at, now)),
            None => "not seen yet".to_owned(),
        }
    };
    let kind = if computer { "computer · " } else { "" };
    format!("{kind}{seen} · paired {}", util::ago(device.paired_at, now))
}

impl Mobile {
    fn act(&mut self, action: &RemoteAction) {
        self.error = host::remote(action).err();
    }

    /// Allow or deny the prompt drawn with id `request`.
    fn answer(&mut self, request: String, allow: bool) {
        self.act(&RemoteAction::AnswerPairing(RemotePairingAnswer { request, allow }));
    }

    /// The local-network toggle, only shown (and only changed) while remote
    /// access is on.
    fn toggle_lan(&mut self) {
        let info = host::remote_status();
        if !info.enabled {
            self.error = Some("Turn “Let phones connect” on first.".into());
            return;
        }
        self.act(&RemoteAction::EnableLan(!info.lan.on));
    }

    fn toggle(&mut self) {
        let on = !host::remote_status().enabled;
        self.act(&RemoteAction::Enable(on));
    }

    pub(crate) fn render(&mut self, view: &ViewInfo) -> El {
        let info = host::remote_status();
        let access = host::remote_access();
        // Drawn again when the code expires (nothing else says so).
        if let RemotePairingState::Offered(offer) = &info.pairing
            && self.expiry.as_ref().map(|(at, _)| *at) != Some(offer.expires_at)
        {
            let left = offer.expires_at.saturating_sub(host::now()) + 1;
            let token = timer_token("expiry");
            host::set_timer(u32::try_from(left * 1000).unwrap_or(u32::MAX), &token);
            self.expiry = Some((offer.expires_at, token));
        }
        self.picked = self.picked.filter(|&i| i < info.devices.len());
        host::set_view_keys(&KEYS.map(str::to_owned));
        let highlighted = highlighted_setting(view);
        let now = host::now();

        let intro = text(
            "Reach this Mac's projects and threads from the Halicarnassus app on your phone: \
             read and start threads, answer prompts, get notified when they finish. Over \
             Tailscale (signed in on the phone as on this Mac) from anywhere, or on this \
             local network without it.",
        )
        .text_sm()
        .text_color("text-muted");
        let switch = ui::toggle("Let phones connect", info.enabled, "toggle");
        let lines = |lines: Vec<(String, &'static str)>| {
            div().flex_col().gap(4.).children(
                lines.into_iter().map(|(line, color)| text(line).text_sm().text_color(color)),
            )
        };
        let paths = info.enabled.then(|| {
            let ts = &info.tailscale;
            // Only where Tailscale runs (its address is known) but `serve`
            // isn't passing connections on: retrying does nothing otherwise.
            let retry = (!ts.busy && !ts.ready && ts.address.is_some())
                .then(|| button("Set up tailscale serve again").on_click("setup"));
            div()
                .flex_col()
                .gap(10.)
                .child(
                    div()
                        .flex_col()
                        .gap(4.)
                        .child(text("Over Tailscale").text_sm().semibold())
                        .child(lines(tailscale_lines(&info)))
                        .when_some(retry, |d, b| d.child(div().flex_row().child(b))),
                )
                .child(
                    div()
                        .flex_col()
                        .gap(4.)
                        .child(ui::toggle("Also on this local network", info.lan.on, "toggle-lan"))
                        .child(lines(lan_lines(&info))),
                )
        });
        let error = info.error.clone().filter(|_| info.enabled);
        // A phone that scanned it, asking: the digits must match the phone's.
        let request = match &info.pairing {
            RemotePairingState::Asking(request) => request.as_ref(),
            _ => None,
        };
        // What A and D answer: this prompt, the one drawn now.
        self.shown = request.map(|request| request.id.clone());
        let request = request.map(|request| {
            // What allowing a computer gives it, said before the Allow.
            let warning = access.asking_computer.then(|| {
                text(
                    "This computer will be able to use this Mac's threads and panels, as if you \
                     were sitting at it. Forget it here to take that back.",
                )
                .text_sm()
                .text_color("warning")
            });
            div()
                .flex_col()
                .gap(8.)
                .p(12.)
                .rounded(8.)
                .border(1.)
                .border_color("accent")
                .child(text(format!("Pair “{}”?", request.name)).semibold())
                .child(
                    text(if access.asking_computer {
                        "Allow it only if the other computer shows these same digits:"
                    } else {
                        "Allow it only if the phone shows these same digits:"
                    })
                    .text_sm()
                    .text_color("text-muted"),
                )
                .child(text(request.code.clone()).text_xl().semibold().mono())
                .when_some(warning, |d, w| d.child(w))
                .child(
                    div()
                        .flex_row()
                        .gap(8.)
                        .child(
                            primary_button("Allow")
                                .on_click(action("pair-allow", &request.id))
                                .tooltip("A"),
                        )
                        .child(
                            button("Deny").on_click(action("pair-deny", &request.id)).tooltip("D"),
                        ),
                )
        });
        let offered = match &info.pairing {
            RemotePairingState::Offered(offer) => Some(offer),
            _ => None,
        };
        let pairing = offered.map(|pairing| {
            div()
                .flex_col()
                .gap(8.)
                .p(12.)
                .rounded(8.)
                .border(1.)
                .border_color("border")
                .child(text("Scan this with the Halicarnassus app").semibold())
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
                        .gap(8.)
                        .child(button("Copy link").on_click("copy-link"))
                        .child(ghost_button("Cancel").on_click("cancel-pair")),
                )
        });
        let pair_button = can_pair(&info).then(|| primary_button("Pair a phone").on_click("pair"));
        let devices = div()
            .flex_col()
            .gap(6.)
            .child(settings_heading("Paired devices", highlighted.as_deref() == Some("devices")));
        let devices = if info.devices.is_empty() {
            devices.child(text("None yet.").text_sm().text_color("text-faint"))
        } else {
            devices.children(info.devices.iter().enumerate().map(|(i, device)| {
                let picked = self.picked == Some(i);
                let computer = is_computer(&access, &device.id);
                let seen = if device.connected {
                    "success"
                } else if picked {
                    "text-muted"
                } else {
                    "text-faint"
                };
                // The name gets the line's room; when the window or the text
                // is too big for that and Forget, it wraps below it.
                let forget = ghost_button("Forget")
                    .flex_none()
                    .tooltip("⌫")
                    .on_click(action("revoke", &device.id));
                div()
                    .id(device_row_id(&device.id))
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(12.)
                    .px(8.)
                    .py(6.)
                    .rounded(6.)
                    .border_1()
                    .border_color(if picked { Color::from("accent") } else { Color::Rgba(0) })
                    .child(
                        div()
                            .flex_col()
                            .w(260.)
                            .grow(1.)
                            .shrink(1.)
                            .min_w(200.)
                            .child(text(device.name.clone()).text_sm().truncate())
                            .child(
                                text(device_line(device, computer, now))
                                    .text_xs()
                                    .truncate()
                                    .text_color(seen),
                            ),
                    )
                    .child(forget)
            }))
        };
        div()
            .size_full()
            .id("mobile-scroll")
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(14.)
            .child(settings_heading("Remote access", highlighted.as_deref() == Some("remote")))
            .child(intro)
            .child(switch)
            .when_some(paths, |d, p| d.child(p))
            .when_some(error, |d, e| d.child(text(e).text_sm().text_color("danger")))
            .when(matches!(info.pairing, RemotePairingState::Used), |d| {
                d.child(
                    text("That QR code was used. Pair a phone again for a new one.")
                        .text_sm()
                        .text_color("text-muted"),
                )
            })
            .when_some(pair_button, |d, b| d.child(div().flex_row().child(b)))
            .when_some(request, |d, r| d.child(r))
            .when_some(pairing, |d, p| d.child(p))
            .when_some(self.error.clone(), |d, e| d.child(text(e).text_sm().text_color("danger")))
            .child(devices)
            .child(
                text(
                    "Keys: Space turns it on or off · L the local network · P pairs a phone · A \
                     or D allows or denies one asking · ↑ ↓ pick a device · ⌫ forgets it",
                )
                .text_xs()
                .text_color("text-faint"),
            )
    }

    pub(crate) fn handle(&mut self, event: UiEvent) {
        // The pairing prompt's Allow and Deny, with the id it was drawn with.
        if let UiEvent::Action(a) = &event
            && let Some((allow, request)) = pair_answer(a)
        {
            self.answer(request.to_owned(), allow);
            return;
        }
        match event {
            UiEvent::Command(c) if c == "toggle" => {
                self.toggle();
                open_settings(Some(&format!("hal.remote/{SETTINGS}")));
            }
            UiEvent::Command(c) if c == "pair" => {
                if !host::remote_status().enabled {
                    self.toggle();
                }
                self.act(&RemoteAction::Pair);
                open_settings(Some(&format!("hal.remote/{SETTINGS}")));
            }
            UiEvent::Action(a) if a == "toggle" => self.toggle(),
            UiEvent::Action(a) if a == "toggle-lan" => self.toggle_lan(),
            UiEvent::Command(c) if c == "toggle-lan" => {
                self.toggle_lan();
                open_settings(Some(&format!("hal.remote/{SETTINGS}")));
            }
            UiEvent::Action(a) if a == "pair" => self.act(&RemoteAction::Pair),
            // The code stops working with the card, not 10 minutes later.
            UiEvent::Action(a) if a == "cancel-pair" => self.act(&RemoteAction::CancelPairing),
            // The host copies it, and clears it with the code.
            UiEvent::Action(a) if a == "copy-link" => self.act(&RemoteAction::CopyPairingLink),
            UiEvent::Action(a) if a == "setup" => self.act(&RemoteAction::SetupServe),
            UiEvent::Action(a) if a.starts_with("revoke:") => {
                self.act(&RemoteAction::Revoke(a.trim_start_matches("revoke:").to_owned()));
            }
            // The code expired: drawn again (after this), without it.
            UiEvent::Timer(token) if self.expiry.as_ref().is_some_and(|(_, t)| *t == token) => {}
            UiEvent::InputKey((input, key)) if input.id.is_empty() => {
                let count = host::remote_status().devices.len();
                match key.as_str() {
                    "a" | "d" => {
                        if let Some(request) = self.shown.clone() {
                            self.answer(request, key == "a");
                        }
                    }
                    "space" => self.toggle(),
                    "l" => self.toggle_lan(),
                    // As the button: not behind a card already up.
                    "p" if can_pair(&host::remote_status()) => self.act(&RemoteAction::Pair),
                    "down" | "up" if count > 0 => {
                        let picked = match (key.as_str(), self.picked) {
                            ("down", picked) => picked.map_or(0, |i| (i + 1).min(count - 1)),
                            (_, picked) => picked.map_or(0, |i| i.saturating_sub(1)),
                        };
                        self.picked = Some(picked);
                        // The picked row in view, as Settings → Computers does.
                        if let Some(device) = host::remote_status().devices.get(picked) {
                            host::scroll_to_node(&device_row_id(&device.id));
                        }
                    }
                    "backspace" => {
                        let devices = host::remote_status().devices;
                        if let Some(device) = self.picked.and_then(|i| devices.get(i)) {
                            self.act(&RemoteAction::Revoke(device.id.clone()));
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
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
    fn says_how_each_path_reaches_the_mac() {
        let info = info();
        assert!(tailscale_lines(&info)[0].0.ends_with("mac.tail1.ts.net:47443"));
        let lan = lan_lines(&info);
        assert!(lan[0].0.ends_with("192.168.1.20:47442"));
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
    fn device_lines_say_when_it_was_seen() {
        let device = RemoteDevice {
            id: "d".into(),
            name: "Pixel".into(),
            paired_at: 0,
            last_seen: Some(1000 - 120),
            connected: false,
        };
        assert_eq!(device_line(&device, false, 1000), "last seen 2 min ago · paired 16 min ago");
        let on = RemoteDevice { connected: true, ..device };
        assert!(device_line(&on, false, 1000).starts_with("connected now"));
        assert!(device_line(&on, true, 1000).starts_with("computer · connected now"));
    }
}
