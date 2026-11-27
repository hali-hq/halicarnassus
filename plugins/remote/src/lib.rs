//! Settings → Mobile: remote access for the Halicarnassus phone apps.
//!
//! Turning it on has the host listen for `tailscale serve` and set that up
//! on a port of its own, so phones on the user's tailnet reach this Mac's
//! projects and threads. "Pair a phone" shows a QR code with a one-time code
//! for the app to scan; paired phones are listed, with when they were last
//! seen, and can be forgotten.
//!
//! Keyboard: the commands (⌘K, rebindable) turn it on or off and pair a
//! phone; with the section focused, Space toggles, P pairs, A and D allow
//! or deny a phone asking to pair, ↑/↓ pick a paired phone and ⌫ forgets
//! it.

use hal_sdk::host::{RemoteDevice, RemoteInfo, RemotePairing};
use hal_sdk::interests::{Interest, Topic};
use hal_sdk::*;

/// The Settings section.
const SETTINGS: &str = "settings";
/// The QR code's scene.
const QR: &str = "pairing-qr";
/// The keys the section takes while it has the keyboard.
const KEYS: [&str; 7] = ["space", "p", "up", "down", "backspace", "a", "d"];

#[derive(Default)]
struct Mobile {
    /// The code on offer, while it's shown.
    pairing: Option<RemotePairing>,
    /// How many phones were paired when it was shown: one more means the
    /// code was used, and it goes.
    paired_before: usize,
    /// The `set-timer` token that takes the code away when it expires.
    expiry: Option<String>,
    /// Why the last thing asked didn't happen.
    error: Option<String>,
    /// The paired phone picked with the keyboard (an index into the list).
    picked: Option<usize>,
    /// The code shown was used (a phone answered, or tried), so the card
    /// went: a new pairing needs a new code.
    code_used: bool,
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

/// What to say about how phones reach the Mac: (line, color token).
fn status_lines(info: &RemoteInfo) -> Vec<(String, &'static str)> {
    let mut lines = Vec::new();
    if !info.enabled {
        return lines;
    }
    if let Some(err) = &info.error {
        lines.push((err.clone(), "danger"));
    }
    if let Some(note) = &info.tailscale_note {
        lines.push((note.clone(), "warning"));
    }
    if info.busy {
        lines.push(("Setting up tailscale serve…".into(), "text-muted"));
    } else if !info.listening && info.error.is_none() {
        lines.push(("Starting…".into(), "text-muted"));
    }
    match (&info.address, info.served) {
        (Some(address), true) => {
            lines.push((format!("Phones on your tailnet reach it at {address}"), "text"));
            lines.push((
                "Inside your tailnet only, and every message is encrypted end to end \
                 between the phone and this Mac."
                    .into(),
                "text-faint",
            ));
        }
        (Some(_), false) if !info.busy => {
            lines.push(("tailscale serve isn't passing connections on yet.".into(), "warning"))
        }
        _ => {}
    }
    lines
}

fn device_line(device: &RemoteDevice, now: u64) -> String {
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

impl Mobile {
    fn toggle(&mut self) {
        let on = !host::remote_status().enabled;
        self.error = host::set_remote_enabled(on).err();
        if !on {
            self.pairing = None;
        }
    }

    fn pair(&mut self) {
        match host::remote_pair() {
            Ok(pairing) => {
                self.paired_before = host::remote_status().devices.len();
                let left = pairing.expires_at.saturating_sub(host::now());
                let token = timer_token("expired");
                host::set_timer(u32::try_from(left * 1000).unwrap_or(u32::MAX), &token);
                self.expiry = Some(token);
                self.pairing = Some(pairing);
                self.code_used = false;
                self.error = None;
            }
            Err(err) => self.error = Some(err),
        }
    }

    fn revoke(&mut self, id: &str) {
        self.error = host::remote_revoke(id).err();
    }

    fn body(&mut self, view: &ViewInfo) -> El {
        let info = host::remote_status();
        // The code was used: the new phone is in the list.
        if self.pairing.is_some() && info.devices.len() > self.paired_before {
            self.pairing = None;
        }
        if !info.enabled {
            self.pairing = None;
        }
        // Used by a phone (allowed, denied, or it hung up): it won't work again.
        if self.pairing.is_some() && !info.pairing_open && info.pair_request.is_none() {
            self.pairing = None;
            self.code_used = true;
        }
        self.picked = self.picked.filter(|&i| i < info.devices.len());
        host::set_view_keys(&KEYS.map(str::to_owned));
        let highlighted = highlighted_setting(view);
        let now = host::now();

        let intro = text(
            "Reach this Mac's projects and threads from the Halicarnassus app on your phone: \
             read and start threads, answer prompts, get notified when they finish. Over \
             Tailscale only: install it on the phone and sign in as you do on this Mac.",
        )
        .text_sm()
        .text_color("text-muted");
        let switch = ui::toggle("Let phones connect", info.enabled, "toggle");
        let status = div().flex_col().gap(4.).children(
            status_lines(&info)
                .into_iter()
                .map(|(line, color)| text(line).text_sm().text_color(color)),
        );
        let retry = (info.enabled && !info.busy && (info.error.is_some() || !info.served))
            .then(|| button("Set up tailscale serve again").on_click("setup"));
        // A phone that scanned it, asking: the digits must match the phone's.
        let request = info.pair_request.as_ref().map(|request| {
            div()
                .flex_col()
                .gap(8.)
                .p(12.)
                .rounded(8.)
                .border(1.)
                .border_color("accent")
                .child(text(format!("Pair “{}”?", request.name)).semibold())
                .child(
                    text("Allow it only if the phone shows these same digits:")
                        .text_sm()
                        .text_color("text-muted"),
                )
                .child(text(request.code.clone()).text_xl().semibold().mono())
                .child(
                    div()
                        .flex_row()
                        .gap(8.)
                        .child(primary_button("Allow").on_click("pair-allow").tooltip("A"))
                        .child(button("Deny").on_click("pair-deny").tooltip("D")),
                )
        });
        let pairing = self.pairing.as_ref().filter(|_| request.is_none()).map(|pairing| {
            div()
                .flex_col()
                .gap(8.)
                .p(12.)
                .rounded(8.)
                .border(1.)
                .border_color("border")
                .child(text("Scan this with the Halicarnassus app").semibold())
                .child(div().w(220.).h(220.).child(vector(QR, &qr_scene(&pairing.qr)).size_full()))
                .child(
                    text(format!(
                        "It works once, for {}.",
                        util::ago(now, pairing.expires_at).trim_end_matches(" ago")
                    ))
                    .text_xs()
                    .text_color("text-faint"),
                )
                .child(text(pairing.link.clone()).text_xs().mono().text_color("text-faint"))
                .child(
                    div()
                        .flex_row()
                        .gap(8.)
                        .child(button("Copy link").on_click("copy-link"))
                        .child(ghost_button("Cancel").on_click("cancel-pair")),
                )
        });
        let pair_button = (info.enabled && info.listening && self.pairing.is_none())
            .then(|| primary_button("Pair a phone").on_click("pair"));
        let devices = div()
            .flex_col()
            .gap(6.)
            .child(settings_heading("Paired phones", highlighted.as_deref() == Some("devices")));
        let devices =
            if info.devices.is_empty() {
                devices.child(text("None yet.").text_sm().text_color("text-faint"))
            } else {
                devices.children(info.devices.iter().enumerate().map(|(i, device)| {
                    let picked = self.picked == Some(i);
                    div()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(12.)
                        .px(8.)
                        .py(6.)
                        .rounded(6.)
                        .when(picked, |d| d.bg("selection"))
                        .child(div().flex_col().child(text(device.name.clone()).text_sm()).child(
                            text(device_line(device, now)).text_xs().text_color(
                                if device.connected { "success" } else { "text-faint" },
                            ),
                        ))
                        .child(ghost_button("Forget").on_click(action("revoke", &device.id)))
                }))
            };
        div()
            .size_full()
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(14.)
            .child(settings_heading("Remote access", highlighted.as_deref() == Some("remote")))
            .child(intro)
            .child(switch)
            .child(status)
            .when_some(retry, |d, b| d.child(div().flex_row().child(b)))
            .when(self.code_used && info.pair_request.is_none(), |d| {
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
                    "Keys: Space turns it on or off · P pairs a phone · A or D allows or denies \
                     one asking · ↑ ↓ pick a phone · ⌫ forgets it",
                )
                .text_xs()
                .text_color("text-faint"),
            )
    }
}

impl Plugin for Mobile {
    fn manifest(&self) -> Manifest {
        manifest("hal.remote", "Mobile")
            .settings(SETTINGS, "Mobile", "globe")
            .setting("remote", "Remote access", "mobile phone android ios tailscale remote access")
            .setting("devices", "Paired phones", "mobile phone pair qr devices revoke forget")
            .command("toggle", "Turn Mobile Access On or Off", None)
            .command("pair", "Pair a Phone…", None)
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // `remote-status` is a settings read.
        interests::subscribe(&[Interest::all(Topic::Settings)]);
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        self.body(view)
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Command(c) if c == "toggle" => {
                self.toggle();
                open_settings(Some(&format!("hal.remote/{SETTINGS}")));
            }
            UiEvent::Command(c) if c == "pair" => {
                if !host::remote_status().enabled {
                    self.toggle();
                }
                self.pair();
                open_settings(Some(&format!("hal.remote/{SETTINGS}")));
            }
            UiEvent::Action(a) if a == "toggle" => self.toggle(),
            UiEvent::Action(a) if a == "pair" => self.pair(),
            UiEvent::Action(a) if a == "cancel-pair" => {
                // The code stops working with the card, not 10 minutes later.
                host::remote_cancel_pairing();
                self.pairing = None;
            }
            UiEvent::Action(a) if a == "copy-link" => {
                // The host copies it, and clears it with the code.
                if self.pairing.is_some() {
                    self.error = host::remote_copy_pairing_link().err();
                }
            }
            UiEvent::Action(a) if a == "setup" => self.error = host::remote_setup_serve().err(),
            UiEvent::Action(a) if a == "pair-allow" || a == "pair-deny" => {
                // Either way the code is used up: the card goes.
                self.pairing = None;
                self.error = host::remote_answer_pairing(a == "pair-allow").err();
            }
            UiEvent::Action(a) if a.starts_with("revoke:") => {
                self.revoke(a.trim_start_matches("revoke:"));
            }
            UiEvent::Timer(token) if self.expiry.as_ref() == Some(&token) => {
                self.pairing = None;
                self.expiry = None;
            }
            UiEvent::InputKey((input, key)) if input.id.is_empty() => {
                let count = host::remote_status().devices.len();
                match key.as_str() {
                    "a" | "d" if host::remote_status().pair_request.is_some() => {
                        self.pairing = None;
                        self.error = host::remote_answer_pairing(key == "a").err();
                    }
                    "space" => self.toggle(),
                    "p" => self.pair(),
                    "down" if count > 0 => {
                        self.picked = Some(self.picked.map_or(0, |i| (i + 1).min(count - 1)));
                    }
                    "up" if count > 0 => {
                        self.picked = Some(self.picked.map_or(0, |i| i.saturating_sub(1)));
                    }
                    "backspace" => {
                        let devices = host::remote_status().devices;
                        if let Some(device) = self.picked.and_then(|i| devices.get(i)) {
                            self.revoke(&device.id);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

export_plugin!(Mobile);

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> RemoteInfo {
        RemoteInfo {
            enabled: true,
            listening: true,
            error: None,
            dns_name: Some("mac.tail1.ts.net".into()),
            address: Some("http://mac.tail1.ts.net:47443".into()),
            served: true,
            busy: false,
            tailscale_note: None,
            pairing_open: true,
            pair_request: None,
            devices: Vec::new(),
        }
    }

    #[test]
    fn says_where_phones_reach_it() {
        let lines = status_lines(&info());
        assert!(lines[0].0.ends_with("http://mac.tail1.ts.net:47443"));
        assert!(lines[1].0.contains("end to end"));
        assert!(status_lines(&RemoteInfo { enabled: false, ..info() }).is_empty());
        let unserved = RemoteInfo { served: false, ..info() };
        assert!(status_lines(&unserved)[0].0.contains("isn't passing"));
        let broken = RemoteInfo {
            error: Some("no".into()),
            tailscale_note: Some("stopped".into()),
            ..info()
        };
        let lines = status_lines(&broken);
        assert_eq!((lines[0].1, lines[1].1), ("danger", "warning"));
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
    fn device_lines_say_when_it_was_seen() {
        let device = RemoteDevice {
            id: "d".into(),
            name: "Pixel".into(),
            paired_at: 0,
            last_seen: Some(1000 - 120),
            connected: false,
        };
        assert_eq!(device_line(&device, 1000), "last seen 2 min ago · paired 16 min ago");
        let on = RemoteDevice { connected: true, ..device };
        assert!(device_line(&on, 1000).starts_with("connected now"));
    }
}
