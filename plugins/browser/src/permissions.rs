//! What sites may do, as the user answered: start a download without a click,
//! use the camera or the microphone. The host asks with a page dialog of
//! one of these kinds (see `webview-dialog`); a saved answer is given back
//! without showing it, and Settings → Browser lists them to forget.

use std::collections::BTreeMap;

use hal_sdk::util;

/// The dialog kinds that are questions for the user, not the page's script.
const KINDS: [&str; 4] = ["download", "camera", "microphone", "camera-microphone"];

/// Whether a page dialog of `kind` asks the user for a permission.
pub fn is_question(kind: &str) -> bool {
    KINDS.contains(&kind)
}

/// The permissions a question of `kind` is about: a page asking for the
/// camera and microphone together gets both or neither.
fn parts(kind: &str) -> &[&str] {
    match kind {
        "camera-microphone" => &["camera", "microphone"],
        "download" => &["download"],
        "camera" => &["camera"],
        "microphone" => &["microphone"],
        _ => &[],
    }
}

/// The question's words, for the bar: "Allow example.com to use your camera?"
pub fn question(kind: &str, site: &str) -> String {
    let site = if site.is_empty() { "this page" } else { site };
    match kind {
        "download" => format!("Allow downloads from {site}?"),
        "camera" => format!("Allow {site} to use your camera?"),
        "microphone" => format!("Allow {site} to use your microphone?"),
        _ => format!("Allow {site} to use your camera and microphone?"),
    }
}

/// A permission's name in Settings.
fn label(part: &str) -> &str {
    match part {
        "download" => "Downloads",
        "camera" => "Camera",
        "microphone" => "Microphone",
        other => other,
    }
}

/// Site ("example.com", "localhost:3000") → permission → allowed.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Permissions(BTreeMap<String, BTreeMap<String, bool>>);

impl Permissions {
    pub fn restore(raw: Option<String>) -> Self {
        Self(util::restore(raw).unwrap_or_default())
    }

    pub fn save(&self) -> Option<String> {
        util::save(&self.0)
    }

    /// The saved answer to a question of `kind` from `site`: no if any part
    /// was turned down, yes if every part was allowed, else ask. A page with
    /// no site (a file) is always asked.
    pub fn saved(&self, site: &str, kind: &str) -> Option<bool> {
        let saved = self.0.get(site).filter(|_| !site.is_empty())?;
        let answers: Vec<Option<bool>> =
            parts(kind).iter().map(|p| saved.get(*p).copied()).collect();
        if answers.contains(&Some(false)) {
            Some(false)
        } else if !answers.is_empty() && answers.iter().all(|a| *a == Some(true)) {
            Some(true)
        } else {
            None
        }
    }

    /// Note the user's answer to a question of `kind` from `site`. Returns
    /// whether anything changed.
    pub fn remember(&mut self, site: &str, kind: &str, allowed: bool) -> bool {
        if site.is_empty() || parts(kind).is_empty() {
            return false;
        }
        let saved = self.0.entry(site.to_owned()).or_default();
        let mut changed = false;
        for part in parts(kind) {
            changed |= saved.insert((*part).to_owned(), allowed) != Some(allowed);
        }
        changed
    }

    /// Forget everything `site` was allowed or refused.
    pub fn forget(&mut self, site: &str) -> bool {
        self.0.remove(site).is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Each site with a line of what it may and may not do, for Settings:
    /// "Camera allowed · Downloads blocked".
    pub fn listed(&self) -> impl Iterator<Item = (&str, String)> {
        self.0.iter().map(|(site, saved)| {
            let line = saved
                .iter()
                .map(|(part, allowed)| {
                    format!("{} {}", label(part), if *allowed { "allowed" } else { "blocked" })
                })
                .collect::<Vec<_>>()
                .join("  ·  ");
            (site.as_str(), line)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_and_microphone_need_both() {
        let mut p = Permissions::default();
        assert_eq!(p.saved("a.com", "camera-microphone"), None);
        p.remember("a.com", "camera", true);
        assert_eq!(p.saved("a.com", "camera"), Some(true));
        assert_eq!(p.saved("a.com", "camera-microphone"), None, "microphone unknown");
        p.remember("a.com", "microphone", false);
        assert_eq!(p.saved("a.com", "camera-microphone"), Some(false), "one refused");
        p.remember("a.com", "camera-microphone", true);
        assert_eq!(p.saved("a.com", "camera-microphone"), Some(true));
        assert_eq!(p.saved("a.com", "download"), None);
    }

    #[test]
    fn pages_without_a_site_are_always_asked() {
        let mut p = Permissions::default();
        assert!(!p.remember("", "download", true));
        assert_eq!(p.saved("", "download"), None);
    }

    #[test]
    fn round_trips_and_forgets() {
        let mut p = Permissions::default();
        p.remember("a.com", "download", false);
        p.remember("a.com", "camera", true);
        let back = Permissions::restore(p.save());
        assert_eq!(back, p);
        let listed: Vec<_> = back.listed().collect();
        assert_eq!(listed, [("a.com", "Camera allowed  ·  Downloads blocked".to_owned())]);
        p.forget("a.com");
        assert!(p.is_empty());
    }
}
