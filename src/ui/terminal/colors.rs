//! Terminal colors: the theme's foreground/background/cursor and 16 ANSI
//! colors (`ansi-*` tokens), the xterm 256-color cube and greys, and
//! truecolor. Colors a program set with OSC 4/10/11 win over all of these.

use alacritty_terminal::{
    term::color::Colors,
    vte::ansi::{Color, NamedColor, Rgb},
};
use std::cell::Cell;

use gpui::{Hsla, Rgba};

use crate::ui::theme;

/// The 16 ANSI colors (normal, then bright): the theme's `ansi-0` …
/// `ansi-15` tokens, resolved once per theme change (they're read per cell).
fn ansi(index: u8) -> Hsla {
    thread_local! {
        static PALETTE: Cell<Option<(u64, [Hsla; 16])>> = const { Cell::new(None) };
    }
    let generation = theme::generation();
    let palette = PALETTE.with(|cache| match cache.get() {
        Some((cached, palette)) if cached == generation => palette,
        _ => {
            let palette = std::array::from_fn(|i| {
                theme::token(&format!("ansi-{i}")).unwrap_or_else(theme::text)
            });
            cache.set(Some((generation, palette)));
            palette
        }
    });
    palette[index as usize & 15]
}

pub fn foreground() -> Hsla {
    theme::text()
}

pub fn background() -> Hsla {
    theme::code_bg()
}

pub fn cursor() -> Hsla {
    theme::text()
}

pub fn selection() -> Hsla {
    theme::selection()
}

fn rgb(value: u32) -> Hsla {
    gpui::rgb(value).into()
}

fn from_rgb(c: Rgb) -> Hsla {
    Rgba { r: c.r as f32 / 255., g: c.g as f32 / 255., b: c.b as f32 / 255., a: 1. }.into()
}

pub fn to_rgb(color: Hsla) -> Rgb {
    let c = Rgba::from(color);
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    Rgb { r: byte(c.r), g: byte(c.g), b: byte(c.b) }
}

/// An entry of the 256-color table (0–15 ANSI, 16–231 cube, 232–255 greys).
pub fn indexed(index: u8) -> Hsla {
    match index {
        0..16 => ansi(index),
        16..232 => {
            let i = index - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v as u32 * 40 };
            let (r, g, b) = (level(i / 36), level((i / 6) % 6), level(i % 6));
            rgb((r << 16) | (g << 8) | b)
        }
        232..=255 => {
            let v = 8 + (index - 232) as u32 * 10;
            rgb((v << 16) | (v << 8) | v)
        }
    }
}

/// The color for an index into alacritty's color table (as used by OSC
/// color queries): 0–255, then foreground, background, cursor, dims…
pub fn table(index: usize, overrides: &Colors) -> Hsla {
    if index < alacritty_terminal::term::color::COUNT
        && let Some(c) = overrides[index]
    {
        return from_rgb(c);
    }
    match index {
        0..256 => indexed(index as u8),
        256 => foreground(),
        257 => background(),
        258 => cursor(),
        // Dim black … dim white.
        259..267 => dim(indexed((index - 259) as u8)),
        267 => foreground(),
        268 => dim(foreground()),
        _ => foreground(),
    }
}

/// A third of the way toward the background, so dim text recedes on light
/// themes as well as dark ones.
fn dim(color: Hsla) -> Hsla {
    let l = color.l + (background().l - color.l) * 0.34;
    Hsla { l, ..color }
}

/// Resolve a cell color.
pub fn resolve(color: &Color, overrides: &Colors) -> Hsla {
    match color {
        Color::Spec(c) => from_rgb(*c),
        Color::Indexed(i) => table(*i as usize, overrides),
        Color::Named(named) => table(*named as usize, overrides),
    }
}

/// Whether a cell's background is the default (left unpainted).
pub fn is_default_bg(color: &Color) -> bool {
    matches!(color, Color::Named(NamedColor::Background))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cube_and_greys() {
        assert_eq!(to_rgb(indexed(16)), Rgb { r: 0, g: 0, b: 0 });
        assert_eq!(to_rgb(indexed(196)), Rgb { r: 255, g: 0, b: 0 });
        assert_eq!(to_rgb(indexed(21)), Rgb { r: 0, g: 0, b: 255 });
        assert_eq!(to_rgb(indexed(231)), Rgb { r: 255, g: 255, b: 255 });
        assert_eq!(to_rgb(indexed(232)), Rgb { r: 8, g: 8, b: 8 });
        assert_eq!(to_rgb(indexed(255)), Rgb { r: 238, g: 238, b: 238 });
    }

    #[test]
    fn overrides_win() {
        let mut colors = Colors::default();
        assert_eq!(
            to_rgb(resolve(&Color::Named(NamedColor::Red), &colors)),
            Rgb { r: 0xf8, g: 0x71, b: 0x71 }
        );
        colors[1] = Some(Rgb { r: 1, g: 2, b: 3 });
        assert_eq!(
            to_rgb(resolve(&Color::Named(NamedColor::Red), &colors)),
            Rgb { r: 1, g: 2, b: 3 }
        );
        assert_eq!(
            to_rgb(resolve(&Color::Spec(Rgb { r: 9, g: 8, b: 7 }), &colors)),
            Rgb { r: 9, g: 8, b: 7 }
        );
        assert_eq!(resolve(&Color::Named(NamedColor::Foreground), &colors), foreground());
    }

    #[test]
    fn ansi_follows_the_theme() {
        let colors = Colors::default();
        let red = || to_rgb(resolve(&Color::Named(NamedColor::Red), &colors));
        assert_eq!(red(), Rgb { r: 0xf8, g: 0x71, b: 0x71 });
        theme::set_overrides(vec![("ansi-1".into(), 0xdc2626ff)]);
        assert_eq!(red(), Rgb { r: 0xdc, g: 0x26, b: 0x26 });
        theme::set_overrides(Vec::new());
        assert_eq!(red(), Rgb { r: 0xf8, g: 0x71, b: 0x71 });
    }
}
