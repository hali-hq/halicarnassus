//! About Halicarnassus: which build is running (version, commit, when it was
//! built), the Claude Code it drives, where it runs from and keeps its data,
//! and whether its source has moved on since. Shown as a card over the app
//! (the menu bar's About, ⌘K) and as the last section of Settings. "Copy
//! details" puts it all on the clipboard, for a bug report.

use hal_sdk::host::AppDetails;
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
}

/// What the card shows, as label and value rows.
fn rows(info: &AppDetails, claude: Option<&str>, home: &str) -> Vec<(&'static str, String)> {
    let mut rows = vec![("Build", format!("{} · {}", info.commit, info.built))];
    rows.push(("Claude Code", claude.unwrap_or("not found").to_owned()));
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
fn details_text(info: &AppDetails, claude: Option<&str>) -> String {
    let mut lines = vec![
        format!("Halicarnassus {} ({}, built {})", info.version, info.commit, info.built),
        format!("Claude Code: {}", claude.unwrap_or("not found")),
        format!("App: {}", info.app_path),
        format!("Data: {}", info.data_dir),
    ];
    if let Some(tree) = &info.source_tree {
        lines.push(match source_status(info) {
            Some(status) => format!("Source: {tree} ({})", status.to_lowercase()),
            None => format!("Source: {tree}"),
        });
    }
    lines.iter().map(|l| format!("{l}\n")).collect()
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
        let claude = host::cli_version();
        let home = host::home_dir();
        let header = div()
            .flex_row()
            .items_center()
            .gap(14.)
            .when_some(info.icon.clone(), |d, path| d.child(image(path).size(56.)))
            .child(
                div().flex_col().gap(2.).child(text("Halicarnassus").text_lg().semibold()).child(
                    text(format!("Version {}", info.version)).text_sm().text_color("text-muted"),
                ),
            );
        let table = div().flex_col().gap(6.).children(
            rows(&info, claude.as_deref(), &home).into_iter().map(|(label, value)| {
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
            .child(table)
            .child(footer)
    }
}

impl Plugin for About {
    fn manifest(&self) -> Manifest {
        manifest("hal.about", "About")
            .window(CARD, "About Halicarnassus", WindowSize::Compact)
            .settings(SETTINGS, "About", "info")
            .setting("version", "Version and build", "about version build commit update")
            .command("open", "About Halicarnassus", None)
            .build()
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        self.body(view.surface == SETTINGS)
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Command(c) if c == "open" => {
                host::open_modal(&format!("hal.about/{CARD}"), "{}")
            }
            UiEvent::Action(a) if a == "copy" => {
                let info = host::app_info();
                host::copy_to_clipboard(&details_text(&info, host::cli_version().as_deref()));
                let token = timer_token("copied");
                host::set_timer(COPIED_MS, &token);
                self.copied = Some(token);
            }
            UiEvent::Timer(token) if self.copied.as_ref() == Some(&token) => self.copied = None,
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
        let text = details_text(&info(true, Some(0)), Some("2.1.0"));
        assert_eq!(
            text,
            "Halicarnassus 0.1.0 (abc123, built 2026-11-24 06:16 UTC)\n\
             Claude Code: 2.1.0\n\
             App: /Applications/Halicarnassus.app\n\
             Data: /Users/me/Library/Application Support/Halicarnassus\n\
             Source: /Users/me/git/halicarnassus (up to date with its source)\n"
        );
        assert!(details_text(&info(false, None), None).contains("Claude Code: not found\n"));
    }
}
