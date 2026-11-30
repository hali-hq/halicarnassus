//! Off-screen rasterization of a plugin [`t::VectorScene`] to PNG bytes
//! (`rasterize-vector-scene`): scene → SVG → `resvg` → PNG.
//!
//! Geometry comes from [`super::vector::pieces_in`] at actual size (`1:1`), so
//! rounded corners, arrowheads, dashes, line caps and NaN filtering match what
//! paints on screen. Theme colors resolve through [`super::view::resolve_color`];
//! a translucent theme-token background (the Glass theme's surfaces) is
//! composited over opaque `app-bg` so exported PNGs stay readable anywhere.
//! Text draws over the shapes in the app's current UI and mono fonts, with the
//! bundled fonts and system fonts loaded into a process-wide `fontdb`.
//! Hotspots are interactive overlays and are left out.

use std::{
    fmt::Write as _,
    sync::{Arc, OnceLock},
};

use gpui::Rgba;
use resvg::{tiny_skia, usvg};

use super::{
    runtime::t,
    vector::{Cmd, Frame, Ink, LINE_HEIGHT, Piece, pieces_in},
};
use crate::ui::{fonts, theme};

/// Largest rasterized dimension along either axis, in px.
const MAX_SIDE: f32 = 8192.;
/// Largest rasterized area, in px (32M px ≈ 128 MB RGBA).
const MAX_PIXELS: u64 = 32_000_000;
/// Largest accepted scale factor.
const MAX_SCALE: f32 = 16.;

/// Rasterize `scene` to PNG bytes at `scale`×, with optional `background`.
pub fn rasterize(
    scene: &t::VectorScene,
    scale: f32,
    background: Option<&t::Color>,
) -> Result<Vec<u8>, String> {
    if !(scale.is_finite() && scale > 0. && scale <= MAX_SCALE) {
        return Err(format!("Scale must be between 0 and {MAX_SCALE} (got {scale})."));
    }
    let frame = Frame::fit(scene, (0., 0.), (scene.width, scene.height))
        .ok_or_else(|| "The scene has no area to rasterize.".to_owned())?;

    let px_w = (scene.width * scale).ceil();
    let px_h = (scene.height * scale).ceil();
    if !(px_w.is_finite() && px_h.is_finite() && px_w >= 1. && px_h >= 1.) {
        return Err("The rasterized size is invalid.".to_owned());
    }
    if px_w > MAX_SIDE || px_h > MAX_SIDE {
        return Err(format!(
            "The rasterized image ({px_w}×{px_h}) exceeds the {MAX_SIDE}px limit."
        ));
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "finite and within 1..=MAX_SIDE just above"
    )]
    let (width, height) = (px_w as u32, px_h as u32);
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(format!("The rasterized image ({width}×{height}) is too large."));
    }

    let fonts_info = FontStack::current();
    let svg = to_svg(scene, &frame, &fonts_info)?;

    let options = usvg::Options { fontdb: Arc::clone(fontdb()), ..Default::default() };
    let tree =
        usvg::Tree::from_str(&svg, &options).map_err(|err| format!("Couldn't parse SVG: {err}"))?;

    let mut pixmap = tiny_skia::Pixmap::new(width, height)
        .ok_or_else(|| "Couldn't allocate the image buffer.".to_owned())?;
    if let Some(bg) = background.map(resolve_background)
        && let Some(fill) = tiny_skia::Color::from_rgba(
            bg.r.clamp(0., 1.),
            bg.g.clamp(0., 1.),
            bg.b.clamp(0., 1.),
            bg.a.clamp(0., 1.),
        )
    {
        pixmap.fill(fill);
    }

    let transform = tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    pixmap.encode_png().map_err(|err| format!("Couldn't encode PNG: {err}"))
}

/// Resolve `bg`; a translucent theme token (Glass's surfaces) is composited
/// over opaque `app-bg` so the exported PNG is opaque and readable anywhere.
fn resolve_background(bg: &t::Color) -> Rgba {
    let fg = Rgba::from(super::view::resolve_color(bg));
    if matches!(bg, t::Color::Token(_)) && fg.a < 1. {
        let base = Rgba::from(theme::app_bg());
        let a = fg.a.clamp(0., 1.);
        let inv = 1. - a;
        Rgba {
            r: fg.r * a + base.r * inv,
            g: fg.g * a + base.g * inv,
            b: fg.b * a + base.b * inv,
            a: 1.,
        }
    } else {
        fg
    }
}

/// Font-family stacks matching the app's active UI and mono fonts.
struct FontStack {
    ui: String,
    mono: String,
}

impl FontStack {
    fn current() -> Self {
        let ui_name = fonts::ui();
        let mono_name = fonts::mono();
        // macOS's `.SF NS` / `.SF NS Mono` variable fonts don't outline in
        // `usvg` (they draw blank), so default/SF picks fall through to
        // bundled `Inter` / `Menlo` & `JetBrains Mono`.
        let ui = if ui_name.as_ref() == fonts::DEFAULT_UI || ui_name.starts_with(".SF ") {
            "'Inter', 'Helvetica Neue', sans-serif".to_owned()
        } else {
            format!("'{}', 'Inter', 'Helvetica Neue', sans-serif", sanitize_family(&ui_name))
        };
        let mono = if mono_name.starts_with(".SF ") {
            "'Menlo', 'JetBrains Mono', monospace".to_owned()
        } else {
            format!("'{}', 'Menlo', 'JetBrains Mono', monospace", sanitize_family(&mono_name))
        };
        Self { ui, mono }
    }
}

fn sanitize_family(name: &str) -> String {
    name.chars()
        .filter(|&c| !matches!(c, '\'' | '"' | '&' | '<' | '>' | ',') && !c.is_control())
        .collect()
}

/// Process-wide font database with system fonts and the app's bundled faces
/// loaded once.
pub(crate) fn fontdb() -> &'static Arc<usvg::fontdb::Database> {
    static DB: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    DB.get_or_init(|| {
        let mut db = usvg::fontdb::Database::new();
        db.load_system_fonts();
        for data in fonts::bundled() {
            db.load_font_data((*data).to_vec());
        }
        for family in ["Inter", "Helvetica Neue", "Geist", "IBM Plex Sans"] {
            if has_family(&db, family) {
                db.set_sans_serif_family(family);
                break;
            }
        }
        for family in ["Menlo", "JetBrains Mono", "Geist Mono", "IBM Plex Mono"] {
            if has_family(&db, family) {
                db.set_monospace_family(family);
                break;
            }
        }
        Arc::new(db)
    })
}

fn has_family(db: &usvg::fontdb::Database, family: &str) -> bool {
    db.query(&usvg::fontdb::Query {
        families: &[usvg::fontdb::Family::Name(family)],
        ..Default::default()
    })
    .is_some()
}

/// Render `scene` to an SVG document in its logical `width × height` space.
fn to_svg(scene: &t::VectorScene, frame: &Frame, fonts_info: &FontStack) -> Result<String, String> {
    let mut out = String::with_capacity(2048);
    fmt_svg(&mut out, scene, frame, fonts_info)
        .map_err(|err| format!("Couldn't format SVG: {err}"))?;
    Ok(out)
}

fn fmt_svg(
    out: &mut String,
    scene: &t::VectorScene,
    frame: &Frame,
    fonts_info: &FontStack,
) -> std::fmt::Result {
    write!(
        out,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">"#,
        w = scene.width,
        h = scene.height,
    )?;
    for piece in pieces_in(scene, frame) {
        write_piece(out, &piece)?;
    }
    for shape in &scene.shapes {
        if let t::VectorShape::Text(text) = shape {
            write_text(out, text, frame, fonts_info)?;
        }
    }
    out.push_str("</svg>");
    Ok(())
}

fn write_piece(out: &mut String, piece: &Piece) -> std::fmt::Result {
    if piece.cmds.is_empty() {
        return Ok(());
    }
    let rgba = Rgba::from(super::view::resolve_color(&piece.color));
    let hex = rgb_hex(rgba);
    out.push_str(r#"<path d=""#);
    for (i, cmd) in piece.cmds.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        match *cmd {
            Cmd::Move((x, y)) => write!(out, "M{x} {y}")?,
            Cmd::Line((x, y)) => write!(out, "L{x} {y}")?,
            Cmd::Cubic((c1x, c1y), (c2x, c2y), (x, y)) => {
                write!(out, "C{c1x} {c1y} {c2x} {c2y} {x} {y}")?
            }
            Cmd::Close => out.push('Z'),
        }
    }
    match piece.ink {
        Ink::Fill => {
            write!(out, r#"" fill="{hex}" stroke="none""#)?;
            if rgba.a < 1. - 1e-4 {
                write!(out, r#" fill-opacity="{:.4}""#, rgba.a.clamp(0., 1.))?;
            }
            out.push_str("/>");
        }
        Ink::Stroke { width, dash, round } => {
            let (cap, join) = if round { ("round", "round") } else { ("butt", "miter") };
            write!(
                out,
                r#"" fill="none" stroke="{hex}" stroke-width="{width}" stroke-linecap="{cap}" stroke-linejoin="{join}""#,
            )?;
            if rgba.a < 1. - 1e-4 {
                write!(out, r#" stroke-opacity="{:.4}""#, rgba.a.clamp(0., 1.))?;
            }
            if let Some((on, off)) = dash {
                write!(out, r#" stroke-dasharray="{on} {off}""#)?;
            }
            out.push_str("/>");
        }
    }
    Ok(())
}

fn write_text(
    out: &mut String,
    text: &t::VectorText,
    frame: &Frame,
    fonts_info: &FontStack,
) -> std::fmt::Result {
    let size = text.size * frame.unit;
    if !(size >= 2. && size.is_finite()) {
        return Ok(());
    }
    let at = (frame.origin.0 + text.x * frame.sx, frame.origin.1 + text.y * frame.sy);
    if !(at.0.is_finite() && at.1.is_finite()) || text.content.trim().is_empty() {
        return Ok(());
    }
    let lines: Vec<&str> = text.content.lines().collect();
    if lines.is_empty() {
        return Ok(());
    }
    let rgba = Rgba::from(super::view::resolve_color(&text.color));
    let hex = rgb_hex(rgba);
    let anchor = match text.align {
        t::VectorAlign::Start => "start",
        t::VectorAlign::Center => "middle",
        t::VectorAlign::End => "end",
    };
    let weight = match text.weight {
        t::Weight::Light => 300,
        t::Weight::Normal => 400,
        t::Weight::Medium => 500,
        t::Weight::Semibold => 600,
        t::Weight::Bold => 700,
    };
    let family = if text.mono { &fonts_info.mono } else { &fonts_info.ui };
    let line_h = size * LINE_HEIGHT;
    let total_h = line_h * lines.len() as f32;
    let top = at.1 - total_h / 2.;
    for (i, line) in lines.iter().enumerate() {
        if line.is_empty() {
            continue;
        }
        let cy = top + (i as f32 + 0.5) * line_h;
        write!(
            out,
            r#"<text x="{x}" y="{cy}" font-family="{family}" font-size="{size}" font-weight="{weight}" fill="{hex}""#,
            x = at.0,
        )?;
        if rgba.a < 1. - 1e-4 {
            write!(out, r#" fill-opacity="{:.4}""#, rgba.a.clamp(0., 1.))?;
        }
        write!(
            out,
            r#" text-anchor="{anchor}" dominant-baseline="central" xml:space="preserve">"#
        )?;
        push_xml_escaped(out, line);
        out.push_str("</text>");
    }
    Ok(())
}

fn rgb_hex(rgba: Rgba) -> String {
    let channel = |v: f32| -> u8 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped to 0.0..=255.0"
        )]
        let byte = (v.clamp(0., 1.) * 255.).round() as u8;
        byte
    };
    format!("#{:02x}{:02x}{:02x}", channel(rgba.r), channel(rgba.g), channel(rgba.b))
}

fn push_xml_escaped(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() && c != '\t' => {}
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_scene() -> t::VectorScene {
        t::VectorScene {
            width: 240.,
            height: 120.,
            fit: t::VectorFit::Contain,
            shapes: vec![
                t::VectorShape::Rect(t::VectorRect {
                    x: 12.,
                    y: 20.,
                    w: 96.,
                    h: 48.,
                    radius: 6.,
                    paint: t::VectorPaint {
                        fill: Some(t::Color::Token("surface-raised".into())),
                        stroke: Some(t::Color::Token("border-strong".into())),
                        stroke_width: 1.5,
                        dash: None,
                    },
                }),
                t::VectorShape::Path(t::VectorPath {
                    start: (108., 44.),
                    segments: vec![t::VectorSegment::LineTo((160., 44.))],
                    closed: false,
                    arrow: true,
                    paint: t::VectorPaint {
                        fill: None,
                        stroke: Some(t::Color::Token("accent".into())),
                        stroke_width: 1.5,
                        dash: None,
                    },
                }),
                t::VectorShape::Circle(t::VectorCircle {
                    x: 190.,
                    y: 44.,
                    radius: 16.,
                    paint: t::VectorPaint {
                        fill: Some(t::Color::Token("series-1".into())),
                        stroke: None,
                        stroke_width: 0.,
                        dash: None,
                    },
                }),
                t::VectorShape::Text(t::VectorText {
                    x: 60.,
                    y: 44.,
                    content: "Hello <world> & 100%".into(),
                    size: 13.,
                    color: t::Color::Token("text".into()),
                    weight: t::Weight::Semibold,
                    mono: false,
                    align: t::VectorAlign::Center,
                }),
                t::VectorShape::Hotspot(t::VectorHotspot {
                    x: 12.,
                    y: 20.,
                    w: 96.,
                    h: 48.,
                    radius: 6.,
                    action: "click".into(),
                    tooltip: "ignored".into(),
                }),
            ],
        }
    }

    #[test]
    fn rasterizes_scene_to_2x_opaque_png() {
        let png = rasterize(&sample_scene(), 2., Some(&t::Color::Token("code-bg".into())))
            .expect("rasterize");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .expect("decode png")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (480, 240));
        // Background corner is opaque and matches `code-bg` (#141417 in default dark).
        let corner = decoded.get_pixel(0, 0).0;
        assert_eq!(corner, [0x14, 0x14, 0x17, 0xff]);
        // Every pixel is opaque when given an opaque background.
        assert!(decoded.pixels().all(|p| p.0[3] == 255));
        // Shapes and text actually drew non-background pixels.
        assert!(decoded.pixels().any(|p| p.0 != corner));
    }

    #[test]
    fn transparent_background_leaves_alpha_zero_around_shapes() {
        let png = rasterize(&sample_scene(), 1., None).expect("rasterize");
        let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .expect("decode png")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (240, 120));
        assert_eq!(decoded.get_pixel(0, 0).0[3], 0);
        // Inside the circle at (190, 44) is opaque.
        assert_eq!(decoded.get_pixel(190, 44).0[3], 255);
    }

    #[test]
    fn translucent_token_background_composites_opaque_over_app_bg() {
        theme::set_overrides(vec![("app-bg".into(), 0x16171db8), ("code-bg".into(), 0x00000021)]);
        let png = rasterize(&sample_scene(), 1., Some(&t::Color::Token("code-bg".into())))
            .expect("rasterize");
        theme::set_overrides(Vec::new());
        let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .expect("decode png")
            .to_rgba8();
        let corner = decoded.get_pixel(0, 0).0;
        assert_eq!(corner[3], 255, "background should be opaque in Glass theme");
        assert!(corner[0] < 0x20 && corner[1] < 0x20 && corner[2] < 0x25, "corner={corner:?}");
    }

    #[test]
    fn rejects_invalid_dimensions_and_scale() {
        let scene = sample_scene();
        assert!(rasterize(&scene, 0., None).is_err());
        assert!(rasterize(&scene, -2., None).is_err());
        assert!(rasterize(&scene, f32::NAN, None).is_err());
        assert!(rasterize(&scene, 100., None).is_err());

        let empty = t::VectorScene {
            width: 0.,
            height: 100.,
            shapes: Vec::new(),
            fit: t::VectorFit::Contain,
        };
        assert!(rasterize(&empty, 2., None).is_err());

        let huge = t::VectorScene {
            width: 10_000.,
            height: 10_000.,
            shapes: Vec::new(),
            fit: t::VectorFit::Contain,
        };
        assert!(rasterize(&huge, 2., None).is_err());
    }

    #[test]
    fn text_renders_visible_pixels() {
        for mono in [false, true] {
            let scene = t::VectorScene {
                width: 200.,
                height: 60.,
                fit: t::VectorFit::Contain,
                shapes: vec![t::VectorShape::Text(t::VectorText {
                    x: 100.,
                    y: 30.,
                    content: "Hello World\nLine 2".into(),
                    size: 16.,
                    color: t::Color::Token("text".into()),
                    weight: t::Weight::Semibold,
                    mono,
                    align: t::VectorAlign::Center,
                })],
            };
            let png =
                rasterize(&scene, 2., Some(&t::Color::Token("code-bg".into()))).expect("rasterize");
            let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
                .expect("decode")
                .to_rgba8();
            let corner = decoded.get_pixel(0, 0).0;
            let drawn = decoded.pixels().filter(|p| p.0 != corner).count();
            assert!(drawn > 200, "mono={mono}: expected text pixels, got only {drawn}");
        }
    }
}
