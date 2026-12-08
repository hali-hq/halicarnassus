//! Tests only: a scene as SVG, in a dark theme's colors, to look at layouts
//! without the app (`cargo test -p diagrams dump -- --ignored`, then open
//! the files it names).

use hal_sdk::{Color, VectorAlign, VectorScene, VectorSegment, VectorShape, Weight};
use std::fmt::Write as _;

fn color(c: &Color) -> String {
    let token = |t: &str| match t {
        "text" => "#e6e6e6",
        "text-muted" => "#a0a0a0",
        "text-faint" => "#707070",
        "surface-raised" => "#2a2b2e",
        "border" => "#3a3b3f",
        "border-strong" => "#55575c",
        "code-bg" => "#1c1d20",
        "accent" => "#6ea8fe",
        _ => "#ff00ff",
    };
    match c {
        Color::Token(t) => token(t).into(),
        Color::Faded((t, a)) => format!("{}{:02x}", token(t), (a.clamp(0., 1.) * 255.) as u8),
        Color::Rgba(v) => format!("#{v:08x}"),
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub fn svg(scene: &VectorScene) -> String {
    // Quick Look thumbnails are square: draw on a square.
    let side = scene.width.max(scene.height);
    let mut out = format!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='700' height='700' \
         viewBox='0 0 {side} {side}' font-family='-apple-system, Helvetica'>\
         <rect width='{w}' height='{h}' fill='#232427'/>",
        w = scene.width,
        h = scene.height
    );
    let paint =
        |fill: &Option<Color>, stroke: &Option<Color>, width: f32, dash: Option<(f32, f32)>| {
            format!(
                "fill='{}' stroke='{}' stroke-width='{}' {}",
                fill.as_ref().map_or_else(|| "none".into(), color),
                stroke.as_ref().map_or_else(|| "none".into(), color),
                width,
                dash.map_or(String::new(), |(d, g)| format!("stroke-dasharray='{d} {g}'"))
            )
        };
    let mut texts = String::new();
    for shape in &scene.shapes {
        match shape {
            VectorShape::Rect(r) => {
                write!(
                    out,
                    "<rect x='{}' y='{}' width='{}' height='{}' rx='{}' {}/>",
                    r.x,
                    r.y,
                    r.w,
                    r.h,
                    r.radius,
                    paint(&r.paint.fill, &r.paint.stroke, r.paint.stroke_width, r.paint.dash)
                )
                .ok();
            }
            VectorShape::Circle(c) => {
                write!(
                    out,
                    "<circle cx='{}' cy='{}' r='{}' {}/>",
                    c.x,
                    c.y,
                    c.radius,
                    paint(&c.paint.fill, &c.paint.stroke, c.paint.stroke_width, c.paint.dash)
                )
                .ok();
            }
            VectorShape::Path(p) => {
                let mut d = format!("M{} {}", p.start.0, p.start.1);
                for s in &p.segments {
                    match s {
                        VectorSegment::LineTo((x, y)) => {
                            write!(d, " L{x} {y}").ok();
                        }
                        VectorSegment::CubicTo(((a, b), (c, e), (x, y))) => {
                            write!(d, " C{a} {b} {c} {e} {x} {y}").ok();
                        }
                    }
                }
                if p.closed {
                    d += " Z";
                }
                let marker = if p.arrow { " marker-end='url(#a)'" } else { "" };
                write!(
                    out,
                    "<path d='{d}' {}{marker}/>",
                    paint(&p.paint.fill, &p.paint.stroke, p.paint.stroke_width, p.paint.dash)
                )
                .ok();
            }
            VectorShape::Text(t) => {
                let anchor = match t.align {
                    VectorAlign::Start => "start",
                    VectorAlign::Center => "middle",
                    VectorAlign::End => "end",
                };
                let lines: Vec<&str> = t.content.split('\n').collect();
                let line_h = t.size * 1.25;
                let top = t.y - line_h * lines.len() as f32 / 2. + line_h * 0.72;
                let weight =
                    if matches!(t.weight, Weight::Semibold | Weight::Bold) { 600 } else { 400 };
                for (k, line) in lines.iter().enumerate() {
                    write!(texts,
                        "<text x='{}' y='{}' font-size='{}' font-weight='{weight}' fill='{}' text-anchor='{anchor}'>{}</text>",
                        t.x,
                        top + k as f32 * line_h,
                        t.size,
                        color(&t.color),
                        esc(line)
                    ).ok();
                }
            }
            VectorShape::Hotspot(h) => {
                write!(out,
                    "<rect x='{}' y='{}' width='{}' height='{}' fill='none' stroke='#6ea8fe' stroke-dasharray='1 3'/>",
                    h.x, h.y, h.w, h.h
                ).ok();
            }
        }
    }
    out += "<defs><marker id='a' viewBox='0 0 10 10' refX='9' refY='5' markerWidth='7' \
            markerHeight='7' orient='auto-start-reverse'><path d='M0 0 L10 5 L0 10 z' \
            fill='#909090'/></marker></defs>";
    out + &texts + "</svg>"
}
