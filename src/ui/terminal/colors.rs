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

/// The theme's terminal colors, as a value: what the terminal core (which
/// runs off the main thread and can't read the theme) answers colour
/// queries with. Taken on the main thread with [`Palette::current`] and
/// swapped in when the theme changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    /// The 16 ANSI colors (normal, then bright): the theme's `ansi-0` …
    /// `ansi-15` tokens.
    pub ansi: [Hsla; 16],
    pub foreground: Hsla,
    pub background: Hsla,
    pub cursor: Hsla,
}

impl Palette {
    /// The theme's, now. Cached per theme change (cells read it).
    pub fn current() -> Palette {
        thread_local! {
            static PALETTE: Cell<Option<(u64, Palette)>> = const { Cell::new(None) };
        }
        let generation = theme::generation();
        PALETTE.with(|cache| match cache.get() {
            Some((cached, palette)) if cached == generation => palette,
            _ => {
                let palette = Palette {
                    ansi: std::array::from_fn(|i| {
                        theme::token(&format!("ansi-{i}")).unwrap_or_else(theme::text)
                    }),
                    foreground: theme::text(),
                    background: theme::code_bg(),
                    cursor: theme::text(),
                };
                cache.set(Some((generation, palette)));
                palette
            }
        })
    }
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

pub fn from_rgb(c: Rgb) -> Hsla {
    Rgba { r: c.r as f32 / 255., g: c.g as f32 / 255., b: c.b as f32 / 255., a: 1. }.into()
}

pub fn to_rgb(color: Hsla) -> Rgb {
    let c = Rgba::from(color);
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    Rgb { r: byte(c.r), g: byte(c.g), b: byte(c.b) }
}

/// An entry of the 256-color table (0–15 ANSI, 16–231 cube, 232–255 greys).
#[cfg(test)]
pub fn indexed(index: u8) -> Hsla {
    indexed_with(&Palette::current(), index)
}

fn indexed_with(palette: &Palette, index: u8) -> Hsla {
    match index {
        0..16 => palette.ansi[index as usize],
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
    table_with(&Palette::current(), index, overrides)
}

/// [`table`] with `palette` for the theme's colors: no theme read, so it
/// runs on any thread.
pub fn table_with(palette: &Palette, index: usize, overrides: &Colors) -> Hsla {
    if index < alacritty_terminal::term::color::COUNT
        && let Some(c) = overrides[index]
    {
        return from_rgb(c);
    }
    let dim = |color: Hsla| dim(color, palette.background);
    match index {
        0..=255 => indexed_with(palette, u8::try_from(index).unwrap_or_default()),
        257 => palette.background,
        258 => palette.cursor,
        // Dim black … dim white.
        259..=266 => dim(indexed_with(palette, u8::try_from(index - 259).unwrap_or_default())),
        268 => dim(palette.foreground),
        // The foreground (256), the bright foreground (267), and any index
        // past the table.
        _ => palette.foreground,
    }
}

/// A third of the way toward the background, so dim text recedes on light
/// themes as well as dark ones.
fn dim(color: Hsla, background: Hsla) -> Hsla {
    let l = color.l + (background.l - color.l) * 0.34;
    Hsla { l, ..color }
}

/// Every colour a program can set fits the protocol's palette.
const _: () =
    assert!(alacritty_terminal::term::color::COUNT <= hal_remote_proto::term::PALETTE_LEN as usize);

/// Resolve a cell color.
#[cfg(test)]
pub fn resolve(color: Color, overrides: &Colors) -> Hsla {
    resolve_with(&Palette::current(), color, overrides)
}

/// [`resolve`] with the theme's colors taken once by the caller (a layout
/// resolves thousands of cells).
pub fn resolve_with(palette: &Palette, color: Color, overrides: &Colors) -> Hsla {
    match color {
        Color::Spec(c) => from_rgb(c),
        Color::Indexed(i) => table_with(palette, i as usize, overrides),
        Color::Named(named) => table_with(palette, named as usize, overrides),
    }
}

/// Whether a cell's background is the default (left unpainted).
pub fn is_default_bg(color: Color) -> bool {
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
            to_rgb(resolve(Color::Named(NamedColor::Red), &colors)),
            Rgb { r: 0xf8, g: 0x71, b: 0x71 }
        );
        colors[1] = Some(Rgb { r: 1, g: 2, b: 3 });
        assert_eq!(
            to_rgb(resolve(Color::Named(NamedColor::Red), &colors)),
            Rgb { r: 1, g: 2, b: 3 }
        );
        assert_eq!(
            to_rgb(resolve(Color::Spec(Rgb { r: 9, g: 8, b: 7 }), &colors)),
            Rgb { r: 9, g: 8, b: 7 }
        );
        assert_eq!(resolve(Color::Named(NamedColor::Foreground), &colors), foreground());
    }

    #[test]
    fn ansi_follows_the_theme() {
        let colors = Colors::default();
        let red = || to_rgb(resolve(Color::Named(NamedColor::Red), &colors));
        assert_eq!(red(), Rgb { r: 0xf8, g: 0x71, b: 0x71 });
        theme::set_overrides(vec![("ansi-1".into(), 0xdc2626ff)]);
        assert_eq!(red(), Rgb { r: 0xdc, g: 0x26, b: 0x26 });
        theme::set_overrides(Vec::new());
        assert_eq!(red(), Rgb { r: 0xf8, g: 0x71, b: 0x71 });
    }
}
