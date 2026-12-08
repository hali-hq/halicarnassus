//! Dark palette loosely modeled on T3 Code: neutral zinc surfaces, quiet
//! borders, and a single sand accent (the app icon's lit stone) for primary
//! actions and what's selected.
//! Other themes (light, OLED black) are plugins (`hal.themes`) that override
//! these tokens.

//!
//! Plugins can override any color by token name (`accent`, `text-muted`, …);
//! the overrides apply to native widgets (markdown, inputs) too.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
};

use gpui::{Hsla, rgb, rgba};

thread_local! {
    static OVERRIDES: RefCell<HashMap<String, Hsla>> = RefCell::new(HashMap::new());
    static GENERATION: Cell<u64> = const { Cell::new(0) };
}

/// Bumped whenever the overrides change, for caches of resolved colors.
pub fn generation() -> u64 {
    GENERATION.with(Cell::get)
}

/// Replace the plugin color overrides: (token, 0xRRGGBBAA), later wins.
pub fn set_overrides(overrides: Vec<(String, u32)>) {
    GENERATION.with(|g| g.set(g.get() + 1));
    OVERRIDES.with(|o| {
        let mut o = o.borrow_mut();
        o.clear();
        for (token, value) in overrides {
            o.insert(token, rgba(value).into());
        }
    });
}

fn overridden(token: &str) -> Option<Hsla> {
    OVERRIDES.with(|o| o.borrow().get(token).copied())
}

macro_rules! colors {
    ($($name:ident = $value:expr;)*) => {
        // Native widgets use some directly; plugins reach all of them by name.
        // Each keeps what it resolved to until the overrides change: these
        // are called per terminal cell and per highlight span, every frame.
        $(#[allow(dead_code, reason = "some are only reached by name, from plugins")]
        pub fn $name() -> Hsla {
            thread_local! {
                static RESOLVED: Cell<Option<(u64, Hsla)>> = const { Cell::new(None) };
            }
            let generation = generation();
            RESOLVED.with(|resolved| match resolved.get() {
                Some((at, color)) if at == generation => color,
                _ => {
                    let color = overridden(&stringify!($name).replace('_', "-")).unwrap_or_else(|| $value.into());
                    resolved.set(Some((generation, color)));
                    color
                }
            })
        })*

        /// A color by token name (`text-muted`), with plugin overrides.
        pub fn token(name: &str) -> Option<Hsla> {
            if let Some(color) = overridden(name) {
                return Some(color);
            }
            match name.replace('-', "_").as_str() {
                "divider" => Some(divider()),
                "on_accent" => Some(on_accent()),
                $(stringify!($name) => Some($value.into()),)*
                _ => None,
            }
        }
    };
}

/// The lines between a split's panes: `border`, unless a theme sets its own
/// (the tiling layout makes them transparent when its panes are islands).
pub fn divider() -> Hsla {
    overridden("divider").unwrap_or_else(border)
}

/// Text and icons on an `accent` fill: `app-bg` made opaque, unless a theme
/// sets its own (Glass's `app-bg` is see-through, so text in it would vanish).
pub fn on_accent() -> Hsla {
    overridden("on-accent").unwrap_or_else(|| Hsla { a: 1., ..app_bg() })
}

colors! {
    app_bg = rgb(0x0e0e10);
    sidebar_bg = rgb(0x131315);
    surface = rgb(0x18181b);
    surface_raised = rgb(0x1f1f23);
    surface_hover = rgb(0x26262b);
    code_bg = rgb(0x141417);
    user_bubble = rgb(0x232328);

    border = rgb(0x26262b);
    border_strong = rgb(0x34343b);

    text = rgb(0xe7e7ea);
    text_muted = rgb(0xa1a1aa);
    text_faint = rgb(0x6b6b76);

    // Sand, from the app icon's lit stone.
    accent = rgb(0xd8bc8c);
    accent_hover = rgb(0xe4cda5);
    accent_soft = rgba(0xd8bc8c2a);
    selection = rgba(0xd8bc8c3d);

    success = rgb(0x4ade80);
    danger = rgb(0xf87171);
    danger_soft = rgba(0xf8717120);
    warning = rgb(0xfbbf24);
    warning_soft = rgba(0xfbbf2418);
    info = rgb(0x7dd3fc);

    // Categorical series: balanced OKLCH lightness (0.67–0.75), >=30° hue gap
    // across 1–7, CR >= 5.6 on dark surfaces, matching Light's hue roles, with
    // `series_8` kept as the themes' neutral grey (SDK, composer, usage).
    series_1 = rgb(0x5b92f5);
    series_2 = rgb(0xcfa43e);
    series_3 = rgb(0xc494f7);
    series_4 = rgb(0xe07a3d);
    series_5 = rgb(0x52ad6c);
    series_6 = rgb(0xe06b92);
    series_7 = rgb(0x36ab9a);
    series_8 = rgb(0x949ca8);

    // Code (`crate::highlight`).
    syntax_comment = rgb(0x6f7280);
    syntax_keyword = rgb(0xc099ff);
    syntax_operator = rgb(0x89ddff);
    syntax_string = rgb(0x9ece6a);
    syntax_number = rgb(0xff9e64);
    syntax_constant = rgb(0xff9e64);
    syntax_function = rgb(0x82aaff);
    syntax_type = rgb(0x4fd6be);
    syntax_tag = rgb(0xff757f);
    syntax_attribute = rgb(0xffc777);
    syntax_variable = rgb(0xe0af68);

    diff_add_bg = rgba(0x4ade8018);
    diff_del_bg = rgba(0xf8717118);

    // Terminal ANSI colors: black, red, green, yellow, blue, magenta, cyan,
    // white, then the bright eight.
    ansi_0 = rgb(0x1f1f23);
    ansi_1 = rgb(0xf87171);
    ansi_2 = rgb(0x4ade80);
    ansi_3 = rgb(0xfbbf24);
    ansi_4 = rgb(0x60a5fa);
    ansi_5 = rgb(0xc084fc);
    ansi_6 = rgb(0x2dd4bf);
    ansi_7 = rgb(0xd4d4d8);
    ansi_8 = rgb(0x6b6b76);
    ansi_9 = rgb(0xfca5a5);
    ansi_10 = rgb(0x86efac);
    ansi_11 = rgb(0xfde68a);
    ansi_12 = rgb(0x93c5fd);
    ansi_13 = rgb(0xd8b4fe);
    ansi_14 = rgb(0x5eead4);
    ansi_15 = rgb(0xfafafa);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_resolve_and_overrides_win() {
        assert_eq!(token("text-muted"), Some(text_muted()));
        assert_eq!(token("no-such-token"), None);
        set_overrides(vec![("accent".into(), 0x7dd3fcff)]);
        assert_eq!(token("accent"), Some(rgba(0x7dd3fcff).into()));
        assert_eq!(accent(), Hsla::from(rgba(0x7dd3fcff)));
        set_overrides(Vec::new());
        assert_eq!(accent(), Hsla::from(rgb(0xd8bc8c)));
    }

    #[test]
    fn text_on_the_accent_is_an_opaque_app_background() {
        set_overrides(vec![("app-bg".into(), 0x11223344)]);
        assert_eq!(token("on-accent"), Some(Hsla { a: 1., ..Hsla::from(rgba(0x11223344)) }));
        set_overrides(vec![("on-accent".into(), 0x000000ff)]);
        assert_eq!(token("on-accent"), Some(rgb(0x000000).into()));
        set_overrides(Vec::new());
    }

    #[test]
    fn a_resolved_color_follows_later_overrides() {
        // Resolved (and kept) before any override, then overridden twice.
        assert_eq!(text_faint(), Hsla::from(rgb(0x6b6b76)));
        set_overrides(vec![("text-faint".into(), 0x112233ff)]);
        assert_eq!(text_faint(), Hsla::from(rgba(0x112233ff)));
        assert_eq!(text_faint(), Hsla::from(rgba(0x112233ff)));
        set_overrides(vec![("text-faint".into(), 0x445566ff)]);
        assert_eq!(text_faint(), Hsla::from(rgba(0x445566ff)));
        set_overrides(Vec::new());
        assert_eq!(text_faint(), Hsla::from(rgb(0x6b6b76)));
    }
}
