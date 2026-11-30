//! About Halicarnassus: which build is running (version, commit, when it was
//! built), its enabled providers, where it runs from and keeps its data,
//! and whether its source has moved on since. Shown as a card over the app
//! (the menu bar's About, ⌘K) and as the last section of Settings. "Copy
//! details" puts it all on the clipboard, for a bug report.
//!
//! A release build updates itself from GitHub releases (the host's updater):
//! the card says whether a newer release is out and installs it, and Settings
//! picks the channel. A copy built from source shows neither.
//!
//! Settings also switches the data folder: this copy's own or the other
//! copy's (Halicarnassus ↔ Halicarnassium), to carry on its threads. The
//! host relaunches the app for that, once the user confirms here.

use hal_sdk::host::{AppDetails, AppUpdates, DataFolderInfo};
use hal_sdk::interests::{Interest, Topic};
use hal_sdk::*;

/// The card over the app.
const CARD: &str = "card";
/// The Settings section.
const SETTINGS: &str = "settings";
/// How long the copy button says "Copied".
const COPIED_MS: u32 = 1500;

#[derive(Default)]
struct About {
    /// The `set-timer` token that resets the copy button, while it says
    /// "Copied".
    copied: Option<String>,
    /// A data folder switch waiting for the user to confirm the relaunch:
    /// "own" or "other".
    switching: Option<String>,
    /// Why the last switch didn't happen.
    switch_error: Option<String>,
}

/// Settings' data folder choice: this copy's own, or the other copy's, with
/// the relaunch to confirm and why a switch was refused.
fn data_folder_row(
    folders: &DataFolderInfo,
    app: &str,
    switching: Option<&str>,
    error: Option<&str>,
) -> El {
    let label = text("Data folder").text_sm().text_color("text-muted").w(96.).flex_none();
    if folders.current == "custom" {
        return div().flex_row().gap(12.).child(label).child(
            text("Set by HAL_DATA_DIR: a switch can't change it.")
                .text_sm()
                .text_color("text-faint"),
        );
    }
    let choice = |name: &str, title: String, folder: &str| {
        let button = if folders.current == name { primary_button(title) } else { button(title) };
        button.on_click(format!("data:{name}")).tooltip(folder.to_owned())
    };
    let other = &folders.other_name;
    let confirm = switching.map(|to| {
        let whose = if to == "own" { "its own data".to_owned() } else { format!("{other}'s data") };
        div()
            .flex_col()
            .gap(8.)
            .p(10.)
            .rounded(8.)
            .bg("surface")
            .border(1.)
            .border_color("border")
            .child(
                text(format!(
                    "Relaunch {app} on {whose}? Turns in progress and terminals stop; threads \
                     resume when you message them. {other} mustn't be using that folder."
                ))
                .text_sm(),
            )
            .child(
                div()
                    .flex_row()
                    .gap(8.)
                    .child(primary_button("Relaunch").on_click("data-relaunch"))
                    .child(ghost_button("Cancel").on_click("data-cancel")),
            )
    });
    div()
        .flex_col()
        .gap(8.)
        .child(
            div().flex_row().items_center().gap(12.).child(label).child(
                div()
                    .flex_row()
                    .gap(6.)
                    .child(choice("own", format!("{app}'s own"), &folders.own_folder))
                    .child(choice("other", format!("{other}'s"), &folders.other_folder)),
            ),
        )
        .when_some(confirm, |d, c| d.child(c))
        .when_some(error, |d, e| d.child(text(e.to_owned()).text_xs().text_color("warning")))
}

fn provider_details(providers: &[ProviderInfo]) -> String {
    let active = providers
        .iter()
        .filter(|p| p.enabled)
        .map(|p| match (p.note.trim(), p.available) {
            ("", true) => p.name.clone(),
            ("", false) => format!("{} (unavailable)", p.name),
            (note, _) => format!("{} ({note})", p.name),
        })
        .collect::<Vec<_>>();
    if active.is_empty() { "None enabled".to_owned() } else { active.join("\n") }
}

/// What the card shows, as label and value rows.
fn rows(info: &AppDetails, providers: &str, home: &str) -> Vec<(&'static str, String)> {
    let mut rows = vec![("Build", format!("{} · {}", info.commit, info.built))];
    rows.push(("Providers", providers.to_owned()));
    rows.push(("App", tilde(&info.app_path, home)));
    rows.push(("Data", tilde(&info.data_dir, home)));
    if let Some(tree) = &info.source_tree {
        rows.push(("Source", tilde(tree, home)));
    }
    rows
}

/// Whether the source has moved on since this build, in words; none when
/// there's no source tree, or it isn't known yet.
fn source_status(info: &AppDetails) -> Option<String> {
    info.source_tree.as_ref()?;
    Some(match info.host_changes? {
        0 => "Up to date with its source".to_owned(),
        1 => "1 file of the app changed since this build: rebuild to update".to_owned(),
        n => format!("{n} files of the app changed since this build: rebuild to update"),
    })
}

/// Everything, as plain text for the clipboard.
fn details_text(name: &str, info: &AppDetails, providers: &str) -> String {
    let mut lines = vec![
        format!("{name} {} ({}, built {})", info.version, info.commit, info.built),
        format!("Providers: {providers}"),
        format!("App: {}", info.app_path),
        format!("Data: {}", info.data_dir),
    ];
    if let Some(tree) = &info.source_tree {
        lines.push(match source_status(info) {
            Some(status) => format!("Source: {tree} ({})", status.to_lowercase()),
            None => format!("Source: {tree}"),
        });
    }
    lines.iter().fold(String::new(), |mut text, l| {
        text.push_str(l);
        text.push('\n');
        text
    })
}

/// What the updater is up to, in words, and whether that's news (a newer
/// release, or an error). None when this copy doesn't update itself.
fn update_line(updates: &AppUpdates) -> Option<(String, bool)> {
    if !updates.supported {
        return None;
    }
    let newer = updates.newer.as_ref().map(|r| r.version.as_str());
    Some(match (updates.phase.as_str(), newer) {
        ("downloading", Some(v)) => (format!("Downloading {v}…"), false),
        ("ready", Some(v)) => (format!("{v} is downloaded and ready to install"), true),
        ("installing", Some(v)) => (format!("Installing {v}…"), false),
        ("installed", Some(v)) => (format!("{v} is installed: restarting…"), false),
        ("checking", _) => ("Checking for updates…".to_owned(), false),
        (_, Some(v)) => (format!("Version {v} is available"), true),
        _ => match (&updates.error, updates.checked, updates.channel.as_str()) {
            (Some(err), _, _) => (format!("Couldn't check for updates: {err}"), true),
            (None, Some(_), _) => ("Up to date".to_owned(), false),
            (None, None, "off") => ("Updates are off".to_owned(), false),
            (None, None, _) => ("Not checked for updates yet".to_owned(), false),
        },
    })
}

/// The updater's line and its buttons.
fn update_row(updates: &AppUpdates) -> Option<El> {
    let (line, news) = update_line(updates)?;
    let busy = matches!(updates.phase.as_str(), "checking" | "downloading" | "installing");
    let buttons = div().flex_row().gap(8.).flex_none().when(!busy, |d| match &updates.newer {
        Some(release) if matches!(updates.phase.as_str(), "ready" | "installed") => {
            d.child(ghost_button("Release notes").on_click("notes")).child(
                primary_button("Restart now").on_click("install").tooltip(release.version.clone()),
            )
        }
        Some(release) => d
            .child(ghost_button("Release notes").on_click("notes"))
            .child(primary_button(format!("Install {}", release.version)).on_click("install")),
        None => d.child(button("Check for updates").on_click("check")),
    });
    Some(
        div()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(12.)
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .min_w_0()
                    .when(busy, |d| d.child(spinner()))
                    .child(
                        text(line)
                            .text_sm()
                            .text_color(if news { "accent" } else { "text-muted" })
                            .min_w_0(),
                    ),
            )
            .child(buttons),
    )
}

/// Settings' channel picker: which releases to follow.
fn channel_row(updates: &AppUpdates) -> Option<El> {
    if !updates.supported {
        return None;
    }
    Some(choice_row(
        "Updates",
        "channel",
        &updates.channel,
        &[("Latest release", "production"), ("Off", "off")],
    ))
}

/// Settings' install picker: whether a newer release goes in by itself.
/// Nothing to pick while updates are off.
fn install_row(updates: &AppUpdates, mode: &str) -> Option<El> {
    if !updates.supported || updates.channel == "off" {
        return None;
    }
    Some(choice_row(
        "Install",
        "install-mode",
        mode,
        &[("When idle", "automatic"), ("Ask first", "ask")],
    ))
}

/// A label and a button per choice, `current`'s highlighted. A click is the
/// action `<action>:<value>`.
fn choice_row(label: &str, action: &str, current: &str, choices: &[(&str, &str)]) -> El {
    let buttons = choices.iter().fold(div().flex_row().gap(6.), |row, (label, value)| {
        let click = format!("{action}:{value}");
        row.child(if current == *value {
            primary_button(*label).on_click(click)
        } else {
            button(*label).on_click(click)
        })
    });
    div()
        .flex_row()
        .items_center()
        .gap(12.)
        .child(text(label).text_sm().text_color("text-muted").w(96.).flex_none())
        .child(buttons)
}

/// `path` with the home folder written `~`.
fn tilde(path: &str, home: &str) -> String {
    match path.strip_prefix(home) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => {
            format!("~{rest}")
        }
        _ => path.to_owned(),
    }
}

impl About {
    fn body(&self, in_settings: bool) -> El {
        let info = host::app_info();
        let updates = host::update_status();
        let providers = provider_details(&host::providers());
        let home = host::home_dir();
        let header = div()
            .flex_row()
            .items_center()
            .gap(14.)
            // The host's app icon, resized for this size: the 512 px PNG
            // (`info.icon`) shrunk on the GPU came out jagged.
            .child(icon("halicarnassus").size(56.))
            .child(
                div().flex_col().gap(2.).child(text(host::app_name()).text_lg().semibold()).child(
                    text(format!("Version {}", info.version)).text_sm().text_color("text-muted"),
                ),
            );
        let table = div().flex_col().gap(6.).children(
            rows(&info, &providers, &home).into_iter().map(|(label, value)| {
                div()
                    .flex_row()
                    .gap(12.)
                    .child(text(label).text_sm().text_color("text-muted").w(96.).flex_none())
                    .child(sel_text(value).text_sm().min_w_0())
            }),
        );
        let copy_label = if self.copied.is_some() { "Copied" } else { "Copy details" };
        let footer = div()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(12.)
            .child(text(source_status(&info).unwrap_or_default()).text_xs().text_color(
                if info.host_changes.unwrap_or(0) > 0 { "warning" } else { "text-faint" },
            ))
            .child(button(copy_label).flex_none().on_click("copy"));
        div()
            .flex_col()
            .gap(16.)
            .when(in_settings, |d| d.size_full().scroll_y().p(18.))
            .when(!in_settings, |d| d.w_full().p(20.))
            .child(header)
            .when_some(update_row(&updates), |d, row| d.child(row))
            .child(table)
            .when(in_settings, |d| {
                let mode = host::update_install_mode();
                let rows = [channel_row(&updates), install_row(&updates, &mode)];
                d.child(div().flex_col().gap(6.).children(rows.into_iter().flatten()))
            })
            .when(in_settings, |d| {
                d.child(data_folder_row(
                    &host::data_folders(),
                    &host::app_name(),
                    self.switching.as_deref(),
                    self.switch_error.as_deref(),
                ))
            })
            .child(footer)
            .when(in_settings, |d| {
                d.child(div().flex_col().gap(8.).p(12.).rounded(8.).border(1.).border_color("danger")
                    .child(text("Danger zone").semibold().text_color("danger"))
                    .child(text("Erase this profile’s conversations, attachments, project list, settings, and custom plugins, then run first-time setup.").text_sm())
                    .child(button("Reset all app data…").text_color("danger").on_click("reset-profile")))
            })
    }
}

/// What came of asking the host's updater: why it wouldn't, on the log.
fn logged(result: Result<(), String>) {
    if let Err(err) = result {
        host::log(&format!("[about] {err}"));
    }
}

impl Plugin for About {
    fn manifest(&self) -> Manifest {
        manifest("hal.about", "About")
            .window(CARD, "About Halicarnassus", WindowSize::Compact)
            .settings(SETTINGS, "About", "info")
            .setting("version", "Version and build", "about version build commit update")
            .setting("updates", "Updates", "update release channel install check")
            .setting("data-folder", "Data folder", "data folder threads switch halicarnassium")
            .setting(
                "reset-profile",
                "Reset all app data",
                "erase delete reset onboarding first run danger",
            )
            .command("open", "About Halicarnassus", None)
            .command("data-folder", "Data Folder…", None)
            .command("check-updates", "Check for Updates", None)
            .command("install-update", "Install Update", None)
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        interests::subscribe(&[
            // The version, the source checkout and the updater
            // (`app_info`, `update_status`).
            Interest::all(Topic::Settings),
            // Provider availability and CLI details.
            Interest::all(Topic::Models),
        ]);
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        self.body(view.surface == SETTINGS)
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Command(c) if c == "open" => {
                host::open_modal(&format!("hal.about/{CARD}"), "{}")
            }
            UiEvent::Command(c) if c == "data-folder" => {
                open_settings(Some(&format!("hal.about/{SETTINGS}")))
            }
            // Picking the other folder asks first: the switch relaunches.
            UiEvent::Action(a) if a.starts_with("data:") => {
                let to = a.trim_start_matches("data:");
                self.switch_error = None;
                self.switching = (host::data_folders().current != to).then(|| to.to_owned());
            }
            UiEvent::Action(a) if a == "data-cancel" => self.switching = None,
            UiEvent::Action(a) if a == "data-relaunch" => {
                if let Some(to) = self.switching.take() {
                    // On success the app quits; a refusal says why here.
                    self.switch_error = host::set_data_folder(&to).err();
                }
            }
            UiEvent::Action(a) if a == "reset-profile" => logged(host::request_profile_reset()),
            UiEvent::Action(a) if a == "copy" => {
                let info = host::app_info();
                host::copy_to_clipboard(&details_text(
                    &host::app_name(),
                    &info,
                    &provider_details(&host::providers()),
                ));
                let token = timer_token("copied");
                host::set_timer(COPIED_MS, &token);
                self.copied = Some(token);
            }
            UiEvent::Timer(token) if self.copied.as_ref() == Some(&token) => self.copied = None,
            // From the palette: the card says what came of it (or that this
            // copy doesn't update itself).
            UiEvent::Command(c) if c == "check-updates" || c == "install-update" => {
                host::open_modal(&format!("hal.about/{CARD}"), "{}");
                if c == "check-updates" {
                    logged(host::check_for_updates());
                } else if host::update_status().newer.is_some() {
                    logged(host::install_update());
                }
            }
            UiEvent::Action(a) if a == "check" => logged(host::check_for_updates()),
            UiEvent::Action(a) if a == "install" => logged(host::install_update()),
            UiEvent::Action(a) if a == "notes" => {
                if let Some(release) = host::update_status().newer {
                    host::open_url(&release.notes_url);
                }
            }
            UiEvent::Action(a) if a.starts_with("channel:") => {
                let channel = a.trim_start_matches("channel:");
                logged(host::set_update_channel(channel));
            }
            UiEvent::Action(a) if a.starts_with("install-mode:") => {
                logged(host::set_update_install_mode(a.trim_start_matches("install-mode:")));
            }
            _ => {}
        }
    }
}

export_plugin!(About);

#[cfg(test)]
mod tests {
    use super::*;

    fn info(source: bool, changes: Option<u32>) -> AppDetails {
        AppDetails {
            version: "0.1.0".into(),
            commit: "abc123".into(),
            built: "2026-11-24 06:16 UTC".into(),
            app_path: "/Applications/Halicarnassus.app".into(),
            data_dir: "/Users/me/Library/Application Support/Halicarnassus".into(),
            icon: None,
            source_tree: source.then(|| "/Users/me/git/halicarnassus".into()),
            host_changes: changes,
        }
    }

    fn updates(phase: &str, newer: Option<&str>) -> AppUpdates {
        AppUpdates {
            supported: true,
            channel: "production".into(),
            phase: phase.into(),
            newer: newer.map(|v| host::AppRelease {
                version: v.into(),
                notes: String::new(),
                notes_url: "https://example.com".into(),
                published: String::new(),
            }),
            checked: Some(1),
            error: None,
        }
    }

    #[test]
    fn the_update_line_says_what_the_updater_is_doing() {
        let line = update_line;
        assert_eq!(line(&AppUpdates { supported: false, ..updates("idle", None) }), None);
        assert_eq!(line(&updates("idle", None)), Some(("Up to date".into(), false)));
        assert_eq!(
            line(&updates("idle", Some("0.2.0"))),
            Some(("Version 0.2.0 is available".into(), true))
        );
        assert_eq!(line(&updates("downloading", Some("0.2.0"))).unwrap().0, "Downloading 0.2.0…");
        assert_eq!(line(&updates("checking", None)).unwrap().0, "Checking for updates…");
        let failed = AppUpdates { error: Some("no network".into()), ..updates("idle", None) };
        assert_eq!(line(&failed), Some(("Couldn't check for updates: no network".into(), true)));
        let off = AppUpdates { channel: "off".into(), checked: None, ..updates("idle", None) };
        assert_eq!(line(&off).unwrap().0, "Updates are off");
        assert!(update_row(&AppUpdates { supported: false, ..updates("idle", None) }).is_none());
        assert!(channel_row(&updates("idle", None)).is_some());
        assert_eq!(
            line(&updates("ready", Some("0.2.0"))),
            Some(("0.2.0 is downloaded and ready to install".into(), true))
        );
        assert_eq!(line(&updates("installing", Some("0.2.0"))).unwrap().0, "Installing 0.2.0…");
    }

    #[test]
    fn the_install_choice_shows_only_while_updates_are_on() {
        assert!(install_row(&updates("idle", None), "automatic").is_some());
        let off = AppUpdates { channel: "off".into(), ..updates("idle", None) };
        assert!(install_row(&off, "automatic").is_none());
        let source = AppUpdates { supported: false, ..updates("idle", None) };
        assert!(install_row(&source, "ask").is_none());
    }

    #[test]
    fn home_is_written_as_a_tilde() {
        assert_eq!(tilde("/Users/me/git/x", "/Users/me"), "~/git/x");
        assert_eq!(tilde("/Users/me", "/Users/me"), "~");
        assert_eq!(tilde("/Users/meg/x", "/Users/me"), "/Users/meg/x", "not a prefix folder");
        assert_eq!(tilde("/x", ""), "/x");
    }

    #[test]
    fn source_status_says_whether_a_rebuild_would_change_anything() {
        assert_eq!(source_status(&info(false, Some(3))), None, "no source tree");
        assert_eq!(source_status(&info(true, None)), None, "not known yet");
        assert_eq!(
            source_status(&info(true, Some(0))).as_deref(),
            Some("Up to date with its source")
        );
        assert!(source_status(&info(true, Some(1))).is_some_and(|s| s.starts_with("1 file ")));
        assert!(source_status(&info(true, Some(4))).is_some_and(|s| s.starts_with("4 files ")));
    }

    #[test]
    fn details_have_everything_on_its_own_line() {
        let text = details_text("Halicarnassus", &info(true, Some(0)), "Claude Code (2.1.0)");
        assert_eq!(
            text,
            "Halicarnassus 0.1.0 (abc123, built 2026-11-24 06:16 UTC)\n\
             Providers: Claude Code (2.1.0)\n\
             App: /Applications/Halicarnassus.app\n\
             Data: /Users/me/Library/Application Support/Halicarnassus\n\
             Source: /Users/me/git/halicarnassus (up to date with its source)\n"
        );
        assert!(
            details_text("Halicarnassium", &info(false, None), &provider_details(&[]))
                .contains("Providers: None enabled\n")
        );
    }
}
