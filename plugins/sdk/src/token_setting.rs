//! A setting that's a number of tokens, or none: a slider of preset sizes,
//! with a last "custom" stop whose size is typed in a field beside it.
//!
//! Idle compaction's threshold and each provider's auto-compact window use
//! it. The plugin owns one [`TokenSetting`] per setting and wires it up:
//!
//! - in `init`, register [`TokenSetting::slider`] with `host::sliders` (with
//!   any other sliders of its own) and call [`TokenSetting::load`];
//! - in `render`, call [`TokenSetting::seen`] with the view's id, then draw
//!   [`TokenSetting::row`] under its own heading and notes;
//! - in `handle`, pass events to [`TokenSetting::handle`] first.
//!
//! The value is kept in the plugin's `kv` under the setting's key: a number,
//! or `none` for none. A key never written reads as the default.

use std::collections::BTreeSet;

use crate::{El, Styled, UiEvent, div, host, slider, text, text_input, util::format_tokens};

/// What's stored for "none" (anything that isn't a number reads as none).
const NONE: &str = "none";
/// Timer after a new view: its field exists once it's drawn.
const SYNC_DELAY_MS: u32 = 30;

/// What doesn't change about a setting.
#[derive(Clone, Copy, Debug)]
pub struct Spec {
    /// The `kv` key, and the start of the slider's action, the field's id
    /// and the sync timer's token: unique within the plugin.
    pub key: &'static str,
    /// The presets, in order: `None` is the "none" stop. A custom stop
    /// follows them.
    pub stops: &'static [Option<u64>],
    /// The value before one is picked.
    pub default: Option<u64>,
    /// What none is called: "Off", "Auto".
    pub none_label: &'static str,
    /// Put before a size beside the slider: "Over " for a threshold.
    pub size_prefix: &'static str,
    /// The smallest size that can be typed (0: any).
    pub min: u64,
}

/// What [`TokenSetting::handle`] made of an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum Handled {
    /// Not this setting's.
    No,
    /// Its own, and the value is as it was.
    Yes,
    /// Its own, and the value changed (and is saved).
    Changed,
}

/// One token-size setting's state.
#[derive(Debug)]
pub struct TokenSetting {
    spec: Spec,
    value: Option<u64>,
    /// The slider is at "custom" though the size is a preset: picked, and
    /// waiting for a number to be typed.
    custom: bool,
    /// What's typed since the field was last filled in, if anything:
    /// applied on Enter or when it loses the keyboard.
    typed: Option<String>,
    /// Why the typed size wasn't taken.
    error: Option<String>,
    /// The views drawn in so far: a new one gets its field filled in.
    views: BTreeSet<u64>,
}

impl TokenSetting {
    /// The setting at its default; [`TokenSetting::load`] reads what's saved.
    pub const fn new(spec: Spec) -> Self {
        Self {
            spec,
            value: spec.default,
            custom: false,
            typed: None,
            error: None,
            views: BTreeSet::new(),
        }
    }

    /// The setting as saved (or its default).
    pub fn load(&mut self) {
        self.value = read(host::kv_get(self.spec.key).as_deref(), self.spec.default);
    }

    /// The current size (`None`: none).
    pub fn value(&self) -> Option<u64> {
        self.value
    }

    /// For `host::sliders`: the presets, then the custom stop.
    pub fn slider(&self) -> (String, u32) {
        (self.spec.key.to_owned(), self.custom_stop() + 1)
    }

    /// Note the view it's drawn in: a new one gets its field filled in.
    pub fn seen(&mut self, view: u64) {
        // Only a new one: views drawn side by side would otherwise take turns
        // refilling the field, wiping what's typed in it.
        if self.views.insert(view) {
            host::set_timer(SYNC_DELAY_MS, &self.sync_token());
        }
    }

    /// Take the setting's own events: its slider, its field and the timer
    /// that fills the field in.
    pub fn handle(&mut self, event: &UiEvent) -> Handled {
        let key = self.spec.key;
        let before = self.value;
        match event {
            UiEvent::Timer(token) if *token == self.sync_token() => {
                self.fill_input();
                self.typed = None;
            }
            UiEvent::Action(a) => {
                let Some(stop) = a.strip_prefix(key).and_then(|rest| rest.strip_prefix(':')) else {
                    return Handled::No;
                };
                let Ok(stop) = stop.parse() else { return Handled::No };
                self.slid(stop);
            }
            UiEvent::InputChanged(state) if state.id == self.input_id() => {
                self.typed = Some(state.text.clone());
                self.error = None;
            }
            UiEvent::InputSubmit(state) if state.id == self.input_id() => self.apply_typed(),
            UiEvent::InputFocus((id, false)) if *id == self.input_id() => self.apply_typed(),
            _ => return Handled::No,
        }
        if self.value == before { Handled::Yes } else { Handled::Changed }
    }

    /// The slider, what it's at, and the field for a custom size.
    pub fn row(&self) -> El {
        let stop = stop_of(self.spec.stops, self.value, self.custom);
        let is_custom = stop == self.custom_stop();
        // "Custom" while it's picked and the size is still a preset.
        let label = match self.value {
            n if self.custom && self.spec.stops.contains(&n) => "Custom".to_owned(),
            Some(n) => format!("{}{}", self.spec.size_prefix, format_tokens(n)),
            None => self.spec.none_label.to_owned(),
        };
        let placeholder = self.spec.none_label.to_lowercase();
        div()
            .flex_col()
            .gap(6.)
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(12.)
                    .child(
                        div().flex_1().child(dimmed_when(slider(self.spec.key, stop), is_custom)),
                    )
                    .child(text(label).w(90.).flex_none().text_sm().text_color("text"))
                    .child(
                        div()
                            .flex_none()
                            .flex_row()
                            .items_center()
                            .gap(6.)
                            .child(
                                div()
                                    .w(90.)
                                    .px(10.)
                                    .py(8.)
                                    .rounded(8.)
                                    .bg("surface")
                                    .border_1()
                                    .border_color("border-strong")
                                    .text_sm()
                                    .child(text_input(self.input_id(), placeholder).max_lines(1)),
                            )
                            // As wide as Settings' units, so the fields line up.
                            .child(text("tokens").w(48.).text_xs().text_color("text-muted")),
                    ),
            )
            .when_some(self.error.clone(), |d, err| {
                d.child(text(err).text_xs().text_color("danger"))
            })
    }

    fn custom_stop(&self) -> u32 {
        u32::try_from(self.spec.stops.len()).unwrap_or(u32::MAX - 1)
    }

    fn input_id(&self) -> String {
        format!("{}-field", self.spec.key)
    }

    fn sync_token(&self) -> String {
        format!("{}-sync", self.spec.key)
    }

    fn set(&mut self, value: Option<u64>) {
        if value != self.value {
            self.value = value;
            let stored = value.map_or_else(|| NONE.to_owned(), |n| n.to_string());
            host::kv_set(self.spec.key, Some(&stored));
        }
        self.fill_input();
        self.typed = None;
    }

    /// The slider moved to `stop`.
    fn slid(&mut self, stop: u32) {
        if stop == self.custom_stop() {
            // Keep the size until a number is typed.
            self.custom = true;
            host::focus_input(&self.input_id());
        } else if let Some(&value) = usize::try_from(stop).ok().and_then(|s| self.spec.stops.get(s))
        {
            self.custom = false;
            self.error = None;
            self.set(value);
        }
    }

    /// Apply what's typed in the field, if anything was.
    fn apply_typed(&mut self) {
        let Some(typed) = self.typed.take() else { return };
        match parse_tokens(&typed, self.spec.min) {
            Ok(value) => {
                self.custom = false;
                self.error = None;
                self.set(value);
            }
            Err(err) => {
                self.error = Some(err.message(self.spec.min, self.spec.none_label));
                // Still unapplied: try again on Enter.
                self.typed = Some(typed);
            }
        }
    }

    /// Put the size in the field (empty: none).
    fn fill_input(&self) {
        host::set_input_text(
            &self.input_id(),
            &self.value.map(|n| n.to_string()).unwrap_or_default(),
        );
    }
}

/// The slider faded while it's on "custom": the field sets the size, and the
/// slider (parked at its end) says nothing about it. Hovering brings it
/// partway back, as it still takes a press or a drag.
fn dimmed_when(slider: El, custom: bool) -> El {
    slider.when(custom, |d| d.opacity(0.35).hover(|s| s.opacity(0.7)))
}

/// A stored value: a number, none, or (never written) the default.
fn read(stored: Option<&str>, default: Option<u64>) -> Option<u64> {
    match stored {
        None => default,
        Some(v) => v.parse().ok().filter(|&n| n > 0),
    }
}

/// The slider's stop for `value`: a preset's; the custom stop (after the
/// presets) for any other size, or when `custom` was picked.
fn stop_of(stops: &[Option<u64>], value: Option<u64>, custom: bool) -> u32 {
    let custom_stop = u32::try_from(stops.len()).unwrap_or(u32::MAX - 1);
    match stops.iter().position(|stop| *stop == value) {
        Some(ix) if !custom => u32::try_from(ix).unwrap_or(custom_stop),
        _ => custom_stop,
    }
}

/// Why a typed size wasn't taken.
#[derive(Debug, PartialEq, Eq)]
enum BadSize {
    NotANumber,
    TooSmall,
}

impl BadSize {
    fn message(&self, min: u64, none_label: &str) -> String {
        let none = none_label.to_lowercase();
        match self {
            BadSize::NotANumber => {
                format!("Type a number of tokens, or leave it empty for {none}.")
            }
            BadSize::TooSmall => format!(
                "Type at least {} tokens, or leave it empty for {none}.",
                format_tokens(min)
            ),
        }
    }
}

/// A typed number of tokens: empty (or 0) is none. Spaces, commas and
/// underscores between digits are ignored, and a trailing `k` or `m`
/// multiplies.
fn parse_tokens(typed: &str, min: u64) -> Result<Option<u64>, BadSize> {
    let digits: String =
        typed.chars().filter(|c| !matches!(c, ' ' | ',' | '_')).collect::<String>().to_lowercase();
    if digits.is_empty() {
        return Ok(None);
    }
    let (number, scale) = match digits.strip_suffix('k') {
        Some(n) => (n, 1_000),
        None => match digits.strip_suffix('m') {
            Some(n) => (n, 1_000_000),
            None => (digits.as_str(), 1),
        },
    };
    let n =
        number.parse::<u64>().ok().and_then(|n| n.checked_mul(scale)).ok_or(BadSize::NotANumber)?;
    match n {
        0 => Ok(None),
        n if n < min => Err(BadSize::TooSmall),
        n => Ok(Some(n)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STOPS: &[Option<u64>] = &[None, Some(200_000), Some(400_000)];

    #[test]
    fn sizes_map_to_slider_stops() {
        for (ix, &size) in STOPS.iter().enumerate() {
            assert_eq!(stop_of(STOPS, size, false) as usize, ix);
            // Custom picked: there, whatever the size.
            assert_eq!(stop_of(STOPS, size, true), 3);
        }
        // Any other size is a custom one.
        assert_eq!(stop_of(STOPS, Some(250_000), false), 3);
    }

    #[test]
    fn typed_sizes() {
        assert_eq!(parse_tokens("120000", 0), Ok(Some(120_000)));
        assert_eq!(parse_tokens(" 120,000 ", 0), Ok(Some(120_000)));
        assert_eq!(parse_tokens("1_000_000", 0), Ok(Some(1_000_000)));
        assert_eq!(parse_tokens("400k", 0), Ok(Some(400_000)));
        assert_eq!(parse_tokens("1M", 0), Ok(Some(1_000_000)));
        assert_eq!(parse_tokens("", 0), Ok(None));
        assert_eq!(parse_tokens("0", 0), Ok(None));
        assert_eq!(parse_tokens("1.5k", 0), Err(BadSize::NotANumber));
        assert_eq!(parse_tokens("-1", 0), Err(BadSize::NotANumber));
        assert_eq!(parse_tokens("99999", 100_000), Err(BadSize::TooSmall));
        assert_eq!(parse_tokens("100k", 100_000), Ok(Some(100_000)));
    }

    #[test]
    fn stored_values() {
        assert_eq!(read(None, Some(400_000)), Some(400_000));
        assert_eq!(read(Some("none"), Some(400_000)), None);
        assert_eq!(read(Some("250000"), None), Some(250_000));
        // Idle compaction's earlier "off" (the key removed) is its default.
        assert_eq!(read(None, None), None);
    }
}
