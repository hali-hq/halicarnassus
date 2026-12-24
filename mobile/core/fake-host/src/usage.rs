//! The fake Mac's app-wide and conversation panels: Usage, shaped like Token
//! usage (a header with range pills, two charts as vector scenes, rows that
//! open a detail with a Back row), and Activity, a thread's own panel that
//! shows the thread it was mounted for.

use hal_remote_proto::view::{
    Align, Color, EventKind, Justify, Length, NodeKind, Style, VectorFit, VectorPaint, VectorPath,
    VectorRect, VectorScene, VectorSegment, VectorShape, Weight,
};

use super::views::Tree;

/// The ranges the header offers, by action suffix and label.
pub const RANGES: [(&str, &str); 3] = [("7d", "7 days"), ("30d", "30 days"), ("all", "All time")];

struct Model {
    id: &'static str,
    name: &'static str,
    /// Its provider's icon: a built-in name or a plugin's own.
    icon: &'static str,
    /// Tokens per day, oldest first, over the last 7 days.
    daily: [u32; 7],
    cost: f32,
}

const MODELS: [Model; 3] = [
    Model {
        id: "opus",
        name: "Claude Opus",
        icon: "bot",
        daily: [120, 340, 260, 410, 380, 150, 290],
        cost: 41.2,
    },
    Model {
        id: "sonnet",
        name: "Claude Sonnet",
        icon: "bot",
        daily: [80, 60, 140, 90, 120, 200, 170],
        cost: 9.8,
    },
    Model {
        id: "kimi",
        name: "Kimi K3 (Pi)",
        icon: "hal.pi/pi",
        daily: [10, 0, 30, 45, 0, 20, 15],
        cost: 2.1,
    },
];

/// How much more a longer range shows than 7 days, so pills change the numbers.
fn scale(range: &str) -> u32 {
    match range {
        "30d" => 4,
        "all" => 11,
        _ => 1,
    }
}

fn token(name: &str) -> Color {
    Color::Token(name.into())
}

fn fill(color: Color) -> VectorPaint {
    VectorPaint { fill: Some(color), stroke: None, stroke_width: 0.0, dash: None }
}

/// The Usage panel for `range`, or one model's detail (`open`). Returns the
/// tree and the scenes it names.
pub fn usage(range: &str, open: Option<&str>) -> (Tree, Vec<(String, VectorScene)>) {
    let mut t = Tree::default();
    let k = scale(range);
    let title =
        t.text("Token usage", vec![Style::FontWeight(Weight::Semibold), Style::TextSize(17.0)]);
    let pills: Vec<u32> = RANGES
        .iter()
        .map(|(id, label)| {
            let on = *id == range;
            let mut style = vec![
                Style::Px(12.0),
                Style::MinH(Length::Px(32.0)),
                Style::FlexRow,
                Style::Items(Align::Center),
                Style::Rounded(8.0),
                Style::TextSize(13.0),
            ];
            if on {
                style.extend([Style::Bg(token("accent-soft")), Style::TextColor(token("accent"))]);
            } else {
                style.extend([Style::Bg(token("surface-raised")), Style::TextColor(token("text"))]);
            }
            let text = t.text(label, vec![]);
            let pill = t.add(NodeKind::Container, style, vec![text]);
            t.on(pill, EventKind::Click, &format!("range:{id}"));
            pill
        })
        .collect();
    let pill_row = t.add(NodeKind::Container, vec![Style::FlexRow, Style::Gap(6.0)], pills);
    let header = t.add(
        NodeKind::Container,
        vec![
            Style::FlexCol,
            Style::Gap(10.0),
            Style::Px(16.0),
            Style::Py(12.0),
            Style::BorderB(1.0),
            Style::BorderColor(token("border")),
        ],
        vec![title, pill_row],
    );
    let mut body = vec![header];
    let mut scenes = Vec::new();
    match open.and_then(|id| MODELS.iter().find(|m| m.id == id)) {
        Some(model) => {
            let chevron = t.add(
                NodeKind::Icon("chevron-left".into()),
                vec![Style::W(Length::Px(16.0)), Style::H(Length::Px(16.0))],
                vec![],
            );
            let label = t.text("All models", vec![]);
            let back = t.add(
                NodeKind::Container,
                vec![
                    Style::FlexRow,
                    Style::Items(Align::Center),
                    Style::Gap(6.0),
                    Style::Px(16.0),
                    Style::MinH(Length::Px(44.0)),
                    Style::TextColor(token("accent")),
                ],
                vec![chevron, label],
            );
            t.on(back, EventKind::Click, "back");
            let heading = t
                .text(model.name, vec![Style::FontWeight(Weight::Semibold), Style::TextSize(20.0)]);
            let total: u32 = model.daily.iter().sum::<u32>() * k;
            let meta = t.text(
                &format!("{total}k tokens · ${:.2}", model.cost * k as f32),
                vec![Style::TextColor(token("text-muted"))],
            );
            let name = format!("usage-{}", model.id);
            scenes.push((name.clone(), bars(&[(model.daily, "series-1")])));
            let chart = chart(&mut t, &name);
            let detail = t.add(
                NodeKind::Container,
                vec![Style::FlexCol, Style::Gap(6.0), Style::Px(16.0), Style::Py(8.0)],
                vec![heading, meta, chart],
            );
            body.extend([back, detail]);
        }
        None => {
            let series: Vec<([u32; 7], &str)> = MODELS
                .iter()
                .zip(["series-1", "series-2", "series-3"])
                .map(|(m, s)| (m.daily, s))
                .collect();
            scenes.push(("usage-daily".to_owned(), bars(&series)));
            scenes.push(("usage-share".to_owned(), share()));
            let daily = section(&mut t, "Tokens per day");
            let daily_chart = chart(&mut t, "usage-daily");
            let share_title = section(&mut t, "By model");
            let share_chart = chart(&mut t, "usage-share");
            body.extend([daily, daily_chart, share_title, share_chart]);
            for (model, series) in MODELS.iter().zip(["series-1", "series-2", "series-3"]) {
                let swatch = t.add(
                    NodeKind::Container,
                    vec![
                        Style::W(Length::Px(10.0)),
                        Style::H(Length::Px(10.0)),
                        Style::Rounded(9999.0),
                        Style::Bg(token(series)),
                    ],
                    vec![],
                );
                let icon = t.add(
                    NodeKind::Icon(model.icon.into()),
                    vec![
                        Style::W(Length::Px(16.0)),
                        Style::H(Length::Px(16.0)),
                        Style::TextColor(token("accent")),
                    ],
                    vec![],
                );
                let name = t.text(model.name, vec![Style::Grow(1.0), Style::Truncate]);
                let total: u32 = model.daily.iter().sum::<u32>() * k;
                let amount = t.text(
                    &format!("{total}k"),
                    vec![Style::Mono, Style::TextColor(token("text-muted"))],
                );
                let row = t.add(
                    NodeKind::Container,
                    vec![
                        Style::FlexRow,
                        Style::Items(Align::Center),
                        Style::Justify(Justify::Between),
                        Style::Gap(10.0),
                        Style::Px(16.0),
                        Style::MinH(Length::Px(44.0)),
                    ],
                    vec![swatch, icon, name, amount],
                );
                t.on(row, EventKind::Click, &format!("open:{}", model.id));
                body.push(row);
            }
        }
    }
    t.add(NodeKind::Container, vec![Style::FlexCol, Style::W(Length::Fraction(1.0))], body);
    (t, scenes)
}

fn section(t: &mut Tree, title: &str) -> u32 {
    t.text(
        title,
        vec![
            Style::Px(16.0),
            Style::Pt(12.0),
            Style::Pb(4.0),
            Style::TextSize(13.0),
            Style::FontWeight(Weight::Semibold),
            Style::TextColor(token("text-faint")),
        ],
    )
}

/// A full-width chart box showing the scene `name`.
fn chart(t: &mut Tree, name: &str) -> u32 {
    let image = t.add(
        NodeKind::Vector(name.into()),
        vec![Style::W(Length::Fraction(1.0)), Style::H(Length::Px(140.0))],
        vec![],
    );
    t.add(NodeKind::Container, vec![Style::Px(16.0)], vec![image])
}

/// Stacked bars, a day each, one color per series.
fn bars(series: &[([u32; 7], &str)]) -> VectorScene {
    let max = (0..7).map(|d| series.iter().map(|s| s.0[d]).sum::<u32>()).max().unwrap_or(1).max(1);
    let mut shapes = Vec::new();
    for day in 0..7 {
        let mut top = 100.0;
        for (values, color) in series {
            let h = values[day] as f32 / max as f32 * 90.0;
            top -= h;
            shapes.push(VectorShape::Rect(VectorRect {
                x: day as f32 * 100.0 / 7.0 + 2.0,
                y: top,
                w: 100.0 / 7.0 - 4.0,
                h,
                radius: 1.0,
                paint: fill(token(color)),
            }));
        }
    }
    shapes.push(VectorShape::Path(VectorPath {
        start: (0.0, 100.0),
        segments: vec![VectorSegment::LineTo((100.0, 100.0))],
        closed: false,
        arrow: false,
        paint: VectorPaint {
            fill: None,
            stroke: Some(token("border-strong")),
            stroke_width: 1.0,
            dash: None,
        },
    }));
    VectorScene { width: 100.0, height: 100.0, fit: VectorFit::Stretch, shapes }
}

/// Each model's share, as one bar split by cost.
fn share() -> VectorScene {
    let total: f32 = MODELS.iter().map(|m| m.cost).sum();
    let mut x = 0.0;
    let mut shapes = Vec::new();
    for (model, color) in MODELS.iter().zip(["series-1", "series-2", "series-3"]) {
        let w = model.cost / total * 100.0;
        shapes.push(VectorShape::Rect(VectorRect {
            x,
            y: 30.0,
            w,
            h: 40.0,
            radius: 0.0,
            paint: fill(token(color)),
        }));
        x += w;
    }
    VectorScene { width: 100.0, height: 100.0, fit: VectorFit::Stretch, shapes }
}

/// Activity, a thread's own panel: says which thread it's for.
pub fn activity(thread: Option<&str>) -> Tree {
    about("Activity", &format!("What happened in thread {}.", thread.unwrap_or("(none)")))
}

/// A coordinator's run, with no workers yet.
pub fn run(thread: Option<&str>) -> Tree {
    about("Run", &format!("Thread {} is the coordinator.", thread.unwrap_or("(none)")))
}

fn about(title: &str, line: &str) -> Tree {
    let mut t = Tree::default();
    let title = t.text(title, vec![Style::FontWeight(Weight::Semibold), Style::TextSize(17.0)]);
    let text = t.text(line, vec![Style::TextColor(token("text-muted"))]);
    t.add(
        NodeKind::Container,
        vec![Style::FlexCol, Style::Gap(8.0), Style::P(16.0)],
        vec![title, text],
    );
    t
}
