//! The same prerequisite descriptions in Welcome and Settings.
use crate::*;

/// Requirement names and the latest check result, for the given plugin.
pub fn requirements(p: &PluginStatus) -> El {
    let names = p.requirements.iter().map(|r| r.title.as_str()).collect::<Vec<_>>().join(", ");
    div()
        .flex_col()
        .gap(4.)
        .child(text(format!("Requires {names}")).text_xs().text_color("text-muted"))
        .when(p.checking_requirements, |d| d.child(text("Checking requirements…").text_xs()))
        .when_some(p.setup_error.clone(), |d, e| d.child(text(e).text_sm().text_color("warning")))
}
