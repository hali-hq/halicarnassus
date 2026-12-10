//! The title row's update button: shown while a newer release is out,
//! downloading or about to go in. A click opens a card with the release's
//! summary, its notes and Install. Nothing downloads until Install, unless
//! updates install by themselves (Settings → About): then the button says the
//! release is downloaded and a restart puts it in.

use hal_sdk::{
    host::{AppRelease, AppUpdates},
    ui::menu_frame,
    *,
};

/// Opens or closes the card.
pub const TOGGLE: &str = "update-card";
/// A press outside the card, or Esc.
pub const CLOSE: &str = "update-card-close";
/// Download (unless that's done) and restart into the release.
pub const INSTALL: &str = "update-install";
/// The release's page.
pub const NOTES: &str = "update-notes";

/// The card, while it's open.
#[derive(Default)]
pub struct Card {
    /// Why Install was refused at once, until the card closes.
    pub refusal: Option<String>,
}

/// The card's width.
const CARD_W: f32 = 340.;
/// How tall the summary gets before it scrolls.
const SUMMARY_MAX_H: f32 = 220.;

/// What the button says, and whether the updater is busy with it (a
/// spinner, nothing to press).
fn label(phase: &str, version: &str) -> (String, bool) {
    match phase {
        "downloading" => (format!("Downloading {version}…"), true),
        // Installed: in place, but the restart hasn't happened (or failed).
        "ready" | "installed" => ("Restart to update".to_owned(), false),
        "installing" => ("Restarting…".to_owned(), true),
        _ => (format!("Update to {version}"), false),
    }
}

/// The release notes' summary: the "## Summary" section (the whole notes up
/// to their first other heading when there's none), without its HTML
/// comments. None when that's empty.
fn summary(notes: &str) -> Option<String> {
    let section = notes.split_once("## Summary").map_or(notes, |(_, rest)| rest);
    let section = section.split("\n## ").next().unwrap_or(section);
    let mut text = String::new();
    let mut rest = section;
    while let Some((before, comment)) = rest.split_once("<!--") {
        text.push_str(before);
        rest = comment.split_once("-->").map_or("", |(_, after)| after);
    }
    text.push_str(rest);
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// The button, with its card when it's open. None while there's nothing to
/// offer: this copy doesn't update itself, updates are off, or it's up to
/// date.
pub fn render(updates: &AppUpdates, card: Option<&Card>) -> Option<El> {
    if !updates.supported || updates.channel == "off" {
        return None;
    }
    let release = updates.newer.as_ref()?;
    let (said, busy) = label(&updates.phase, &release.version);
    let button = div()
        .id("update-button")
        .flex_none()
        .flex_row()
        .items_center()
        .gap(5.)
        .h(24.)
        .px(10.)
        .rounded(12.)
        .text_xs()
        .medium()
        .bg("accent")
        .text_color("app-bg")
        .hover(|s| s.bg("accent-hover"))
        .on_click(TOGGLE)
        .child(if busy { spinner() } else { icon("arrow-up").size(12.) })
        .child(text(said));
    // The card is the button's sibling, so a click in it isn't the button's.
    Some(div().relative().flex_none().child(button).when_some(card, |d, card| {
        d.child(card_view(updates, release, busy, card.refusal.as_deref()))
    }))
}

/// The card under the button: which release, its summary, why the last try
/// failed, and what to do.
fn card_view(updates: &AppUpdates, release: &AppRelease, busy: bool, refusal: Option<&str>) -> El {
    let ready = matches!(updates.phase.as_str(), "ready" | "installed");
    let hint = if ready {
        "It's downloaded. Restarting puts it in."
    } else {
        "Installing downloads it, then restarts the app."
    };
    let actions = if busy {
        div().flex_row().items_center().gap(8.).child(spinner()).child(
            text(label(&updates.phase, &release.version).0).text_sm().text_color("text-muted"),
        )
    } else {
        div()
            .flex_row()
            .justify_end()
            .gap(8.)
            .child(ghost_button("Release notes").on_click(NOTES))
            .child(
                primary_button(if ready { "Restart now" } else { "Install and restart" })
                    .on_click(INSTALL),
            )
    };
    menu_frame(OverlayAnchor::BelowRight, CLOSE)
        .id("update-card")
        .w(CARD_W)
        .p(12.)
        .gap(8.)
        .child(text(format!("Halicarnassus {}", release.version)).semibold().text_color("text"))
        .child(
            text(format!("You have {}. {hint}", host::app_info().version))
                .text_xs()
                .text_color("text-muted"),
        )
        .when_some(summary(&release.notes), |d, summary| {
            d.child(
                div().id("update-summary").max_h(SUMMARY_MAX_H).scroll_y().child(markdown(summary)),
            )
        })
        .when_some(refusal.or(updates.error.as_deref()), |d, err| {
            d.child(text(err.to_owned()).text_xs().text_color("danger"))
        })
        .child(actions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_button_says_where_the_update_is() {
        assert_eq!(label("idle", "0.5.0"), ("Update to 0.5.0".to_owned(), false));
        assert_eq!(label("checking", "0.5.0"), ("Update to 0.5.0".to_owned(), false));
        assert_eq!(label("downloading", "0.5.0"), ("Downloading 0.5.0…".to_owned(), true));
        assert_eq!(label("ready", "0.5.0"), ("Restart to update".to_owned(), false));
        assert_eq!(label("installing", "0.5.0"), ("Restarting…".to_owned(), true));
        assert_eq!(label("installed", "0.5.0"), ("Restart to update".to_owned(), false));
    }

    #[test]
    fn the_summary_is_the_notes_summary_section() {
        let notes = "## Summary\n\n<!-- summary -->\nA proper installer.\n\n- **Windows:** Setup.exe.\n<!-- /summary -->\n\n## Changes since v0.4.1\n\n- a commit";
        assert_eq!(
            summary(notes).as_deref(),
            Some("A proper installer.\n\n- **Windows:** Setup.exe.")
        );
    }

    #[test]
    fn notes_without_a_summary_give_their_first_section() {
        assert_eq!(summary("Fixes.\n## Changes\n- x").as_deref(), Some("Fixes."));
        assert_eq!(summary("## Summary\n<!-- summary -->\n<!-- /summary -->\n## Changes"), None);
        assert_eq!(summary(""), None);
    }
}
