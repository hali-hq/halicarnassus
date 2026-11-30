use super::*;
use crate::{diagram::Estimate, mermaid::sequence::draw};

fn scene(src: &str) -> VectorScene {
    draw(src, &mut Estimate).unwrap().scene
}

fn rects(scene: &VectorScene) -> Vec<&VectorRect> {
    scene
        .shapes
        .iter()
        .filter_map(|s| match s {
            VectorShape::Rect(r) => Some(r),
            _ => None,
        })
        .collect()
}

fn texts<'a>(scene: &'a VectorScene, content: &str) -> Vec<&'a VectorText> {
    scene
        .shapes
        .iter()
        .filter_map(|s| match s {
            VectorShape::Text(t) if t.content == content => Some(t),
            _ => None,
        })
        .collect()
}

/// The long vertical lines: lifelines, by x.
fn lifelines(scene: &VectorScene) -> Vec<f32> {
    scene
        .shapes
        .iter()
        .filter_map(|s| match s {
            VectorShape::Path(p) => match p.segments.as_slice() {
                [VectorSegment::LineTo((x, y))]
                    if *x == p.start.0 && (y - p.start.1).abs() > 40. =>
                {
                    Some(*x)
                }
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn assert_inside(scene: &VectorScene) {
    let (w, h) = (scene.width, scene.height);
    let fits = |(x, y): (f32, f32)| x >= 0. && y >= 0. && x <= w && y <= h;
    for s in &scene.shapes {
        let ok = match s {
            VectorShape::Rect(r) => fits((r.x, r.y)) && fits((r.x + r.w, r.y + r.h)),
            VectorShape::Text(t) => fits((t.x, t.y)),
            VectorShape::Circle(c) => fits((c.x, c.y)),
            VectorShape::Path(p) => {
                let ends = p.segments.iter().map(|s| match s {
                    VectorSegment::LineTo(to) | VectorSegment::CubicTo((_, _, to)) => *to,
                });
                std::iter::once(p.start).chain(ends).all(fits)
            }
            VectorShape::Hotspot(_) => true,
        };
        assert!(ok, "outside {w}x{h}: {s:?}");
    }
}

#[test]
fn columns_make_room_for_their_messages() {
    let medium = "a message wider than headers";
    let s = scene(&format!("sequenceDiagram\nA->>B: hi\nB->>C: {medium}\nC-->>A: ok"));
    let lines = lifelines(&s);
    assert_eq!(lines.len(), 3);
    assert!(lines[0] < lines[1] && lines[1] < lines[2]);
    let (tw, _) = Estimate.one(medium, MSG_SIZE);
    assert!(lines[2] - lines[1] >= tw + MSG_PAD * 2., "{lines:?}");
    // A short message keeps its columns as close as their headers allow.
    assert!(lines[1] - lines[0] < tw);
    assert_inside(&s);
}

#[test]
fn wraps_long_messages_notes_and_headers() {
    let long_msg = "start with ANTHROPIC_CUSTOM_HEADERS and some extra details to wrap";
    let long_span = "PUT /v8/management/thread-prefs {thread: work, mode: switch}";
    let long_head = "Very Long Participant Header Name Here";
    let long_note = "A fairly long note that should wrap onto multiple lines instead of stretching";
    let s = scene(&format!(
        "sequenceDiagram\n\
         participant A as {long_head}\n\
         participant B\n\
         participant C\n\
         participant D\n\
         A->>B: {long_msg}\n\
         A->>D: {long_span}\n\
         Note right of C: {long_note}"
    ));
    let lines = lifelines(&s);
    assert_eq!(lines.len(), 4);
    // Adjacent message wrapped instead of stretching B..A to the full single-line width.
    let (single_w, _) = Estimate.one(long_msg, MSG_SIZE);
    assert!(lines[1] - lines[0] < single_w, "{lines:?} vs {single_w}");
    // Multi-column message had room across 3 gaps so it stayed on one line.
    assert_eq!(texts(&s, long_span).len(), 1);
    // Long header and side note wrapped onto multiple lines.
    assert!(s.shapes.iter().any(|sh| matches!(sh, VectorShape::Text(t) if t.content.contains('\n') && t.content.contains("Very Long"))));
    assert!(s.shapes.iter().any(|sh| matches!(sh, VectorShape::Text(t) if t.content.contains('\n') && t.content.contains("fairly long note"))));
    assert_inside(&s);
}

#[test]
fn spans_share_what_they_need() {
    // A wide message from A to C, over B: the two gaps share the room.
    let long = "x".repeat(80);
    let s = scene(&format!(
        "sequenceDiagram\nparticipant A\nparticipant B\nparticipant C\nA->>C: {long}"
    ));
    let lines = lifelines(&s);
    let (tw, _) = Estimate.one(&long, MSG_SIZE);
    assert!(lines[2] - lines[0] >= tw + MSG_PAD * 2.);
    assert!(((lines[1] - lines[0]) - (lines[2] - lines[1])).abs() < 1.);
}

#[test]
fn messages_go_down_the_page_in_order() {
    let s =
        scene("sequenceDiagram\nA->>B: first\nB->>A: second\nA->>A: third\nNote over A,B: fourth");
    let ys: Vec<f32> =
        ["first", "second", "third", "fourth"].iter().map(|t| texts(&s, t)[0].y).collect();
    assert!(ys.windows(2).all(|w| w[0] < w[1]), "{ys:?}");
    assert_inside(&s);
}

#[test]
fn self_messages_and_side_notes_stay_in_the_scene() {
    let s = scene(
        "sequenceDiagram\nA->>B: x\nB->>B: think about it for a long while\n\
         Note right of B: a note on the right\nNote left of A: and one on the left",
    );
    assert_inside(&s);
}

#[test]
fn frames_hold_what_happens_in_them() {
    let s = scene(
        "sequenceDiagram\nparticipant A\nparticipant B\nparticipant C\n\
         loop Every minute\n  alt is ok\n    A->>B: inner\n  else failed\n    A->>C: other\n  end\nend",
    );
    // The frames are the outlines without a fill.
    let frames: Vec<&VectorRect> = rects(&s)
        .into_iter()
        .filter(|r| r.paint.fill.is_none() && r.paint.stroke.is_some())
        .collect();
    assert_eq!(frames.len(), 2);
    // The inner one closes, and is drawn, first.
    let (inner, outer) = (frames[0], frames[1]);
    assert!(outer.x < inner.x && outer.y < inner.y);
    assert!(outer.x + outer.w > inner.x + inner.w && outer.y + outer.h > inner.y + inner.h);
    for t in ["inner", "other"] {
        let t = texts(&s, t)[0];
        assert!(inner.x < t.x && t.x < inner.x + inner.w);
        assert!(inner.y < t.y && t.y < inner.y + inner.h);
    }
    // Each keyword and condition shows, `else`'s too.
    for t in ["loop", "[Every minute]", "alt", "[is ok]", "[failed]"] {
        assert_eq!(texts(&s, t).len(), 1, "{t}");
    }
    assert_inside(&s);
}

#[test]
fn activations_draw_bars_where_they_open_and_close() {
    let s = scene(
        "sequenceDiagram\nA->>+B: go\nB->>+B: again\nB-->>-B: done\nB-->>-A: back\n\
         activate A\nA->>B: left open",
    );
    let mut bars: Vec<&VectorRect> = rects(&s).into_iter().filter(|r| r.w == BAR_W).collect();
    assert_eq!(bars.len(), 3);
    bars.sort_by(|a, b| a.x.total_cmp(&b.x));
    // A's (left open to the end), then B's, the nested one to its right and
    // within its run.
    let (a, b, nested) = (bars[0], bars[1], bars[2]);
    assert!(a.x < b.x && b.x < nested.x && nested.x - b.x == BAR_STEP);
    assert!(b.y < nested.y && nested.y + nested.h < b.y + b.h);
    assert!(a.y >= b.y + b.h);
    assert_inside(&s);
}

#[test]
fn rects_and_boxes_tint_with_their_colors() {
    let s = scene(
        "sequenceDiagram\nbox rgb(200, 220, 255) Backend\nparticipant A\nparticipant B\nend\n\
         rect rgb(191, 223, 255)\nA->>B: x\nend",
    );
    let mut tints: Vec<u32> = rects(&s)
        .iter()
        .filter_map(|r| match r.paint.fill {
            Some(Color::Rgba(c)) => Some(c),
            _ => None,
        })
        .collect();
    tints.sort_unstable();
    assert_eq!(tints, [0xbfdfff00 | TINT_ALPHA, 0xc8dcff00 | TINT_ALPHA]);
    assert_eq!(texts(&s, "Backend").len(), 1);
    // A translucent color stays as it was.
    assert!(matches!(tint(Color::Rgba(0x11223310)), Color::Rgba(0x11223310)));
}

#[test]
fn long_diagrams_repeat_their_headers_below() {
    let short = scene("sequenceDiagram\nA->>B: x");
    assert_eq!(texts(&short, "A").len(), 1);
    let many = "A->>B: x\nB-->>A: y\n".repeat(12);
    let long = scene(&format!("sequenceDiagram\n{many}"));
    assert_eq!(texts(&long, "A").len(), 2);
    assert_inside(&long);
}

#[test]
fn autonumber_draws_numbers() {
    let s = scene("sequenceDiagram\nautonumber\nA->>B: x\nB->>A: y");
    assert_eq!(texts(&s, "1").len(), 1);
    assert_eq!(texts(&s, "2").len(), 1);
}

#[test]
fn realistic_diagrams_draw() {
    for src in REALISTIC {
        let s = scene(src);
        assert!(s.width > 100. && s.height > 100.);
        assert_inside(&s);
    }
}

#[test]
fn garbage_never_panics() {
    // Every example, cut short anywhere (between multibyte chars too).
    let mut sources: Vec<String> = Vec::new();
    for src in REALISTIC {
        for (i, _) in src.char_indices().step_by(5) {
            sources.push(src[..i].to_owned());
        }
    }
    sources.extend(
        [
            "sequenceDiagram\n->>",
            "sequenceDiagram\n-->>-",
            "sequenceDiagram\nA->>+",
            "sequenceDiagram\n<<->>B",
            "sequenceDiagram\nNote over ,: x",
            "sequenceDiagram\nNote over A,: x",
            "sequenceDiagram\nend\nend\nelse\nand\ndeactivate X\ndeactivate X",
            "sequenceDiagram\nparticipant @{ }\nparticipant X@{\"type\":\"",
            "sequenceDiagram\nbox rgb(\nparticipant A",
            "sequenceDiagram\nA->>A: #\nA->>A: &#;\nA->>A: #99999999999;",
            "sequenceDiagram\nautonumber 4294967295 4294967295\nA->>B\nA->>B",
            "sequenceDiagram\nrect\nend\nloop\nend\ntitle\ntitle:",
            "sequenceDiagram\nÄ-xÖ: ü\nÖ--)Ä\nNote left of Ä: 🚀<br>ラベル",
            "sequenceDiagram\nloop\nalt\nelse\nNote right of A:\nend\nA->>+A:\nA->>-A:",
        ]
        .map(String::from),
    );
    for src in &sources {
        let _ = crate::mermaid::draw(src, &mut Estimate);
    }
}

/// What models write: an auth flow, a request through services with
/// retries, an agent calling tools.
const REALISTIC: [&str; 3] = [
    r#"sequenceDiagram
    autonumber
    actor User
    participant Browser
    participant App as Web App
    participant IdP as Identity Provider (OAuth)
    participant API as Resource API

    User->>Browser: Click "Sign in"
    Browser->>App: GET /login
    App-->>Browser: 302 Redirect to IdP (state, code_challenge)
    Browser->>+IdP: GET /authorize?client_id=...&code_challenge=...
    IdP-->>Browser: Login page
    User->>Browser: Enter credentials
    Browser->>IdP: POST /login
    alt credentials valid
        IdP-->>-Browser: 302 Redirect with ?code=abc&state=xyz
        Browser->>+App: GET /callback?code=abc
        App->>+IdP: POST /token (code, code_verifier)
        IdP-->>-App: access_token, id_token, refresh_token
        Note over App: Validate id_token signature<br/>and nonce
        App-->>-Browser: Set-Cookie: session=...
    else invalid credentials
        IdP-->>Browser: 401 Invalid credentials
    end
    Browser->>App: GET /dashboard
    App->>API: GET /me (Bearer access_token)
    API-->>App: 200 { user }
    App-->>Browser: Render dashboard"#,
    r#"sequenceDiagram
    participant C as Client
    box rgb(240, 240, 255) Edge
    participant GW as API Gateway
    end
    box Backend services
    participant O as Order Service
    participant P as Payment Service
    participant I as Inventory
    end
    participant Q as Event Bus

    C->>GW: POST /orders
    GW->>+O: createOrder(req)
    O->>I: reserve(items)
    I-->>O: reserved
    loop Up to 3 retries (exponential backoff)
        O->>+P: charge(card, amount)
        alt 2xx
            P-->>O: charged
        else 5xx / timeout
            P--xO: error
            Note right of O: wait 2^n * 100ms
        end
        deactivate P
    end
    opt payment failed after retries
        O->>I: release(items)
        O-->>GW: 402 Payment Required
    end
    par notify
        O-)Q: OrderCreated
    and audit
        O-)Q: AuditLog
    end
    O-->>-GW: 201 Created
    GW-->>C: 201 { orderId }"#,
    r#"sequenceDiagram
    title Agent loop with tools
    actor U as User
    participant A as Agent
    participant M as Model API
    participant T as Tool runner
    participant FS@{ "type": "database" } as Files

    U->>A: "Fix the failing test"
    activate A
    loop until the model stops calling tools
        A->>+M: messages + tool definitions
        M-->>-A: tool_use: read_file(path)
        critical tool call
            A->>+T: read_file("src/lib.rs")
            T->>FS: open + read
            FS-->>T: bytes
            T-->>-A: tool_result
        option permission denied
            T-->>A: is_error: true
        end
        A->>A: append result to transcript
    end
    break the model answers
        M-->>A: end_turn: "Fixed it by …"
    end
    A-->>U: Summary of the change
    deactivate A
    rect rgba(0, 128, 255, 0.1)
        Note over U,A: The user reviews the diff
    end"#,
];

/// Draws the examples as SVG files into the folder `$SEQ_SVG`, to look at
/// while working on the look: `SEQ_SVG=/tmp/seq cargo test -p diagrams svg
/// -- --ignored`. The colors are a dark theme's, near enough.
#[test]
#[ignore]
fn svg() {
    let Ok(dir) = std::env::var("SEQ_SVG") else { return };
    std::fs::create_dir_all(&dir).unwrap();
    for (i, src) in REALISTIC.iter().enumerate() {
        std::fs::write(format!("{dir}/{i}.svg"), to_svg(&scene(src))).unwrap();
    }
}

fn to_svg(s: &VectorScene) -> String {
    use std::fmt::Write;

    let color = |c: &Color| -> String {
        match c {
            Color::Rgba(v) => format!(
                "rgba({},{},{},{})",
                v >> 24,
                (v >> 16) & 255,
                (v >> 8) & 255,
                (v & 255) as f32 / 255.
            ),
            Color::Token(t) => match t.as_str() {
                "text" => "#e6e6e6",
                "text-muted" => "#a0a0a0",
                "text-faint" => "#808080",
                "surface-raised" => "#2a2a2e",
                "border" => "#3a3a3e",
                "border-strong" => "#55555a",
                "code-bg" => "#1c1c1f",
                "accent" => "#6ea8fe",
                "accent-soft" => "#1f3350",
                "warning-soft" => "#3a3220",
                _ => "#f0f",
            }
            .into(),
            Color::Faded((t, a)) => match t.as_str() {
                "text" => format!("rgba(230,230,230,{a})"),
                "accent" => format!("rgba(110,168,254,{a})"),
                "warning" => format!("rgba(230,180,80,{a})"),
                _ => "#f0f".into(),
            },
        }
    };
    let paint = |p: &hal_sdk::VectorPaint| {
        let mut out = format!("fill=\"{}\" ", p.fill.as_ref().map_or_else(|| "none".into(), color));
        if let Some(stroke) = &p.stroke {
            let _ =
                write!(out, "stroke=\"{}\" stroke-width=\"{}\" ", color(stroke), p.stroke_width);
        }
        if let Some((d, g)) = p.dash {
            let _ = write!(out, "stroke-dasharray=\"{d} {g}\" ");
        }
        out
    };
    let (w, h) = (s.width, s.height);
    let mut out = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" \
         viewBox=\"0 0 {w} {h}\" font-family=\"-apple-system, Helvetica\">\
         <rect width=\"{w}\" height=\"{h}\" fill=\"#1c1c1f\"/>\
         <defs><marker id=\"a\" viewBox=\"0 0 10 10\" refX=\"9\" refY=\"5\" markerWidth=\"6\" \
         markerHeight=\"6\" orient=\"auto-start-reverse\">\
         <path d=\"M0,0 L10,5 L0,10 z\" fill=\"#808080\"/></marker></defs>"
    );
    for shape in &s.shapes {
        match shape {
            VectorShape::Rect(r) => {
                let _ = write!(
                    out,
                    "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"{}\" {}/>",
                    r.x,
                    r.y,
                    r.w,
                    r.h,
                    r.radius,
                    paint(&r.paint)
                );
            }
            VectorShape::Circle(c) => {
                let _ = write!(
                    out,
                    "<circle cx=\"{}\" cy=\"{}\" r=\"{}\" {}/>",
                    c.x,
                    c.y,
                    c.radius,
                    paint(&c.paint)
                );
            }
            VectorShape::Path(p) => {
                let mut d = format!("M{},{}", p.start.0, p.start.1);
                for seg in &p.segments {
                    let _ = match seg {
                        VectorSegment::LineTo((x, y)) => write!(d, " L{x},{y}"),
                        VectorSegment::CubicTo((a, b, c)) => {
                            write!(d, " C{},{} {},{} {},{}", a.0, a.1, b.0, b.1, c.0, c.1)
                        }
                    };
                }
                if p.closed {
                    d += " Z";
                }
                let marker = if p.arrow { "marker-end=\"url(#a)\"" } else { "" };
                let _ = write!(out, "<path d=\"{d}\" {} {marker}/>", paint(&p.paint));
            }
            VectorShape::Text(t) => {
                let anchor = match t.align {
                    hal_sdk::VectorAlign::Start => "start",
                    hal_sdk::VectorAlign::Center => "middle",
                    hal_sdk::VectorAlign::End => "end",
                };
                let weight =
                    if matches!(t.weight, Weight::Semibold | Weight::Bold) { 600 } else { 400 };
                let lines: Vec<&str> = t.content.lines().collect();
                let lh = t.size * 1.25;
                let y0 = t.y - lh * (lines.len() as f32 - 1.) / 2.;
                for (k, line) in lines.iter().enumerate() {
                    let esc = line.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
                    let _ = write!(
                        out,
                        "<text x=\"{}\" y=\"{}\" font-size=\"{}\" font-weight=\"{weight}\" \
                         text-anchor=\"{anchor}\" dominant-baseline=\"central\" fill=\"{}\">{esc}</text>",
                        t.x,
                        y0 + lh * k as f32,
                        t.size,
                        color(&t.color)
                    );
                }
            }
            VectorShape::Hotspot(_) => {}
        }
    }
    out + "</svg>"
}
