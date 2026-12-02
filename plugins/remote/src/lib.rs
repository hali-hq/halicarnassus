//! Settings → Mobile and Settings → Computers (`hal.remote`).
//!
//! - [`mobile`]: this Mac as a server for the Halicarnassus phone apps (over
//!   Tailscale and the local network), QR pairing, and paired phones.
//! - [`computers`]: this Mac as a client of other Halicarnassus instances
//!   (headless Linux servers or other Macs), pairing by link with six-digit
//!   comparison, status, counts, rename, retry, and forget.

mod computers;
mod mobile;

use hal_sdk::interests::{Interest, Topic};
use hal_sdk::*;

#[derive(Default)]
struct Remote {
    mobile: mobile::Mobile,
    computers: computers::Computers,
}

impl Plugin for Remote {
    fn manifest(&self) -> Manifest {
        manifest("hal.remote", "Remote")
            .description(
                "Settings → Mobile and Computers: phone access and pairing with other computers",
            )
            .settings(mobile::SETTINGS, "Mobile", "globe")
            .setting("remote", "Remote access", "mobile phone android ios tailscale remote access")
            .setting(
                "devices",
                "Paired devices",
                "mobile phone computer panels pair qr devices revoke forget",
            )
            .settings(computers::SETTINGS, "Computers", "cpu")
            .setting(
                "computers",
                "Paired computers",
                "computers remote server linux headless tailscale paired",
            )
            .setting(
                "add-computer",
                "Add a computer",
                "add computer pair link connect server remote",
            )
            .command("toggle", "Turn Mobile Access On or Off", None)
            .command("pair", "Pair a Phone…", None)
            .command("toggle-lan", "Turn Mobile Access on the Local Network On or Off", None)
            .command("add-computer", "Add a Computer…", None)
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // Both `remote-status` and `remote-computers` live on the `settings` topic.
        interests::subscribe(&[Interest::all(Topic::Settings)]);
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            computers::SETTINGS => self.computers.render(view),
            _ => self.mobile.render(view),
        }
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        if self.computers.handles(view, &event) {
            self.computers.handle(event);
        } else {
            self.mobile.handle(event);
        }
    }
}

export_plugin!(Remote);
