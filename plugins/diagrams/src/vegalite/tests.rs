//! Whole charts from specs as models write them. With `VL_SVG_DIR` set,
//! each is also written there as an SVG (in Dark's colors) to look at.

use hal_sdk::{Color, VectorAlign, VectorScene, VectorSegment, VectorShape, Weight};

use super::draw;
use crate::diagram::Estimate;

pub const GROUPED: &str = r##"{
  "$schema": "https://vega.github.io/schema/vega-lite/v5.json",
  "description": "Quarterly revenue by region",
  "title": "Revenue by quarter and region",
  "data": {"values": [
    {"quarter": "Q1", "region": "North", "revenue": 120},
    {"quarter": "Q1", "region": "South", "revenue": 95},
    {"quarter": "Q1", "region": "West", "revenue": 70},
    {"quarter": "Q2", "region": "North", "revenue": 135},
    {"quarter": "Q2", "region": "South", "revenue": 110},
    {"quarter": "Q2", "region": "West", "revenue": 88},
    {"quarter": "Q3", "region": "North", "revenue": 150},
    {"quarter": "Q3", "region": "South", "revenue": 102},
    {"quarter": "Q3", "region": "West", "revenue": 97},
    {"quarter": "Q4", "region": "North", "revenue": 170},
    {"quarter": "Q4", "region": "South", "revenue": 130},
    {"quarter": "Q4", "region": "West", "revenue": 115}
  ]},
  "mark": "bar",
  "encoding": {
    "x": {"field": "quarter", "type": "nominal", "title": "Quarter"},
    "xOffset": {"field": "region"},
    "y": {"field": "revenue", "type": "quantitative", "title": "Revenue ($K)"},
    "color": {"field": "region", "type": "nominal", "title": "Region"},
    "tooltip": [{"field": "region"}, {"field": "quarter"}, {"field": "revenue", "format": "$,.0f"}]
  }
}"##;

pub const STACKED: &str = r##"{
  "$schema": "https://vega.github.io/schema/vega-lite/v5.json",
  "title": "Open issues by severity",
  "width": 500,
  "height": 260,
  "data": {"values": [
    {"team": "Platform", "severity": "Critical", "count": 3},
    {"team": "Platform", "severity": "High", "count": 8},
    {"team": "Platform", "severity": "Low", "count": 14},
    {"team": "Mobile", "severity": "Critical", "count": 1},
    {"team": "Mobile", "severity": "High", "count": 5},
    {"team": "Mobile", "severity": "Low", "count": 9},
    {"team": "Web", "severity": "Critical", "count": 2},
    {"team": "Web", "severity": "High", "count": 11},
    {"team": "Web", "severity": "Low", "count": 6},
    {"team": "Data", "severity": "High", "count": 4},
    {"team": "Data", "severity": "Low", "count": 3}
  ]},
  "mark": {"type": "bar", "tooltip": true},
  "encoding": {
    "x": {"field": "team", "type": "nominal", "sort": "-y", "axis": {"labelAngle": 0}},
    "y": {"field": "count", "type": "quantitative", "aggregate": "sum", "title": "Issues"},
    "color": {"field": "severity", "type": "nominal", "sort": ["Critical", "High", "Low"],
              "scale": {"domain": ["Critical", "High", "Low"]}}
  }
}"##;

pub const LINES: &str = r##"{
  "$schema": "https://vega.github.io/schema/vega-lite/v5.json",
  "title": {"text": "Monthly active users", "subtitle": "2024, by platform"},
  "data": {"values": [
    {"month": "2024-01-01", "platform": "iOS", "users": 42000},
    {"month": "2024-02-01", "platform": "iOS", "users": 45500},
    {"month": "2024-03-01", "platform": "iOS", "users": 47100},
    {"month": "2024-04-01", "platform": "iOS", "users": 51800},
    {"month": "2024-05-01", "platform": "iOS", "users": 55200},
    {"month": "2024-06-01", "platform": "iOS", "users": 58900},
    {"month": "2024-01-01", "platform": "Android", "users": 38000},
    {"month": "2024-02-01", "platform": "Android", "users": 39200},
    {"month": "2024-03-01", "platform": "Android", "users": 43800},
    {"month": "2024-04-01", "platform": "Android", "users": 44100},
    {"month": "2024-05-01", "platform": "Android", "users": 49700},
    {"month": "2024-06-01", "platform": "Android", "users": 53300},
    {"month": "2024-01-01", "platform": "Web", "users": 21000},
    {"month": "2024-02-01", "platform": "Web", "users": 20400},
    {"month": "2024-03-01", "platform": "Web", "users": 22900},
    {"month": "2024-04-01", "platform": "Web", "users": 24600},
    {"month": "2024-05-01", "platform": "Web", "users": 23800},
    {"month": "2024-06-01", "platform": "Web", "users": 26100}
  ]},
  "mark": {"type": "line", "point": true},
  "encoding": {
    "x": {"field": "month", "type": "temporal", "timeUnit": "yearmonth", "title": "Month"},
    "y": {"field": "users", "type": "quantitative", "title": "Users"},
    "color": {"field": "platform", "type": "nominal"}
  }
}"##;

pub const SCATTER: &str = r##"{
  "$schema": "https://vega.github.io/schema/vega-lite/v5.json",
  "title": "Response time vs payload size",
  "data": {"values": [
    {"size_kb": 12, "ms": 45, "endpoint": "/users"},
    {"size_kb": 48, "ms": 120, "endpoint": "/users"},
    {"size_kb": 80, "ms": 160, "endpoint": "/users"},
    {"size_kb": 20, "ms": 60, "endpoint": "/orders"},
    {"size_kb": 95, "ms": 310, "endpoint": "/orders"},
    {"size_kb": 150, "ms": 420, "endpoint": "/orders"},
    {"size_kb": 5, "ms": 22, "endpoint": "/health"},
    {"size_kb": 7, "ms": 25, "endpoint": "/health"},
    {"size_kb": 210, "ms": 380, "endpoint": "/reports"},
    {"size_kb": 260, "ms": 520, "endpoint": "/reports"},
    {"size_kb": 130, "ms": 240, "endpoint": "/reports"}
  ]},
  "mark": {"type": "circle", "size": 80, "opacity": 0.8},
  "encoding": {
    "x": {"field": "size_kb", "type": "quantitative", "title": "Payload (KB)"},
    "y": {"field": "ms", "type": "quantitative", "title": "p50 latency (ms)"},
    "color": {"field": "endpoint", "type": "nominal", "legend": {"title": "Endpoint"}},
    "tooltip": [{"field": "endpoint"}, {"field": "size_kb", "title": "KB"}, {"field": "ms", "title": "ms"}]
  }
}"##;

pub const DONUT: &str = r##"{
  "$schema": "https://vega.github.io/schema/vega-lite/v5.json",
  "title": "Where the time goes",
  "data": {"values": [
    {"stage": "Build", "minutes": 14},
    {"stage": "Test", "minutes": 22},
    {"stage": "Deploy", "minutes": 6},
    {"stage": "Review", "minutes": 18}
  ]},
  "mark": {"type": "arc", "innerRadius": 60},
  "encoding": {
    "theta": {"field": "minutes", "type": "quantitative", "stack": true},
    "color": {"field": "stage", "type": "nominal", "sort": null}
  },
  "view": {"stroke": null}
}"##;

pub const PIE_LABELS: &str = r##"{
  "data": {"values": [{"category": "A", "value": 4}, {"category": "B", "value": 6}, {"category": "C", "value": 10}]},
  "encoding": {"theta": {"field": "value", "type": "quantitative", "stack": true}, "color": {"field": "category", "type": "nominal", "legend": null}},
  "layer": [
    {"mark": {"type": "arc", "outerRadius": 100}},
    {"mark": {"type": "text", "radius": 120}, "encoding": {"text": {"field": "category", "type": "nominal"}}}
  ]
}"##;

pub const LINE_RULE: &str = r##"{
  "$schema": "https://vega.github.io/schema/vega-lite/v5.json",
  "title": "Daily p95 latency against the SLO",
  "data": {"values": [
    {"date": "2024-11-01", "p95": 182}, {"date": "2024-11-02", "p95": 175}, {"date": "2024-11-03", "p95": 190},
    {"date": "2024-11-04", "p95": 240}, {"date": "2024-11-05", "p95": 260}, {"date": "2024-11-06", "p95": 210},
    {"date": "2024-11-07", "p95": 198}, {"date": "2024-11-08", "p95": 185}, {"date": "2024-11-09", "p95": 179},
    {"date": "2024-11-10", "p95": 230}, {"date": "2024-11-11", "p95": 205}, {"date": "2024-11-12", "p95": 192}
  ]},
  "layer": [
    {
      "mark": {"type": "line", "interpolate": "monotone"},
      "encoding": {
        "x": {"field": "date", "type": "temporal", "title": null},
        "y": {"field": "p95", "type": "quantitative", "title": "p95 (ms)"}
      }
    },
    {
      "mark": {"type": "rule", "color": "#e45756", "strokeDash": [6, 4], "size": 1.5},
      "encoding": {"y": {"datum": 220}}
    },
    {
      "mark": {"type": "text", "align": "right", "dx": -4, "dy": -8, "color": "#e45756"},
      "encoding": {"x": {"value": "width"}, "y": {"datum": 220}, "text": {"value": "SLO 220 ms"}}
    }
  ]
}"##;

pub const HORIZONTAL: &str = r##"{
  "data": {"values": [
    {"language": "Rust", "files": 412}, {"language": "TypeScript", "files": 388},
    {"language": "Python", "files": 120}, {"language": "Shell", "files": 35},
    {"language": "Markdown documentation", "files": 210}
  ]},
  "mark": "bar",
  "encoding": {
    "y": {"field": "language", "type": "nominal", "sort": "-x", "title": null},
    "x": {"field": "files", "type": "quantitative", "title": "Files"}
  }
}"##;

pub const HISTOGRAM: &str = r##"{
  "data": {"values": [
    {"t": 12}, {"t": 15}, {"t": 18}, {"t": 21}, {"t": 22}, {"t": 25}, {"t": 26}, {"t": 27}, {"t": 31},
    {"t": 33}, {"t": 34}, {"t": 35}, {"t": 38}, {"t": 41}, {"t": 44}, {"t": 52}, {"t": 58}, {"t": 75}
  ]},
  "mark": "bar",
  "encoding": {
    "x": {"field": "t", "bin": {"maxbins": 10}, "title": "Build time (s)"},
    "y": {"aggregate": "count", "title": "Builds"}
  }
}"##;

pub const STACKED_AREA: &str = r##"{
  "data": {"values": [
    {"week": "2024-09-02", "kind": "Bugs", "n": 12}, {"week": "2024-09-09", "kind": "Bugs", "n": 9},
    {"week": "2024-09-16", "kind": "Bugs", "n": 14}, {"week": "2024-09-23", "kind": "Bugs", "n": 7},
    {"week": "2024-09-02", "kind": "Features", "n": 5}, {"week": "2024-09-09", "kind": "Features", "n": 8},
    {"week": "2024-09-16", "kind": "Features", "n": 6}, {"week": "2024-09-23", "kind": "Features", "n": 11},
    {"week": "2024-09-02", "kind": "Chores", "n": 3}, {"week": "2024-09-09", "kind": "Chores", "n": 4},
    {"week": "2024-09-16", "kind": "Chores", "n": 2}, {"week": "2024-09-23", "kind": "Chores", "n": 5}
  ]},
  "mark": "area",
  "encoding": {
    "x": {"field": "week", "type": "temporal", "title": "Week"},
    "y": {"field": "n", "type": "quantitative", "stack": "zero", "title": "Pull requests"},
    "color": {"field": "kind", "type": "nominal"}
  }
}"##;

pub const HEATMAP: &str = r##"{
  "data": {"values": [
    {"day": "Mon", "hour": "9am", "commits": 4}, {"day": "Mon", "hour": "12pm", "commits": 9}, {"day": "Mon", "hour": "3pm", "commits": 6},
    {"day": "Tue", "hour": "9am", "commits": 7}, {"day": "Tue", "hour": "12pm", "commits": 3}, {"day": "Tue", "hour": "3pm", "commits": 12},
    {"day": "Wed", "hour": "9am", "commits": 2}, {"day": "Wed", "hour": "12pm", "commits": 8}, {"day": "Wed", "hour": "3pm", "commits": 5}
  ]},
  "mark": "rect",
  "encoding": {
    "x": {"field": "hour", "type": "ordinal", "sort": ["9am", "12pm", "3pm"]},
    "y": {"field": "day", "type": "ordinal"},
    "color": {"field": "commits", "type": "quantitative"}
  }
}"##;

pub const BAR_LABELS: &str = r##"{
  "data": {"values": [{"model": "Haiku", "score": 71.2}, {"model": "Sonnet", "score": 84.5}, {"model": "Opus", "score": 90.1}]},
  "encoding": {
    "x": {"field": "model", "type": "nominal", "sort": null, "axis": {"title": null}},
    "y": {"field": "score", "type": "quantitative", "scale": {"domain": [0, 100]}, "title": "Score (%)"}
  },
  "layer": [
    {"mark": {"type": "bar", "color": "steelblue"}},
    {"mark": {"type": "text", "dy": -10}, "encoding": {"text": {"field": "score", "type": "quantitative", "format": ".1f"}}}
  ]
}"##;

pub const MEAN_RULE: &str = r##"{
  "$schema": "https://vega.github.io/schema/vega-lite/v5.json",
  "width": "container",
  "autosize": {"type": "fit", "contains": "padding"},
  "config": {"view": {"stroke": "transparent"}, "axis": {"labelFontSize": 12}},
  "data": {"values": [
    {"date": "2024-01-15", "precip": 3.2}, {"date": "2024-01-28", "precip": 1.1}, {"date": "2024-02-10", "precip": 4.5},
    {"date": "2024-03-03", "precip": 2.0}, {"date": "2024-03-19", "precip": 2.8}, {"date": "2024-04-07", "precip": 5.1},
    {"date": "2024-05-12", "precip": 0.9}, {"date": "2024-06-02", "precip": 0.4}, {"date": "2024-07-21", "precip": 0.2},
    {"date": "2024-08-30", "precip": 0.6}, {"date": "2024-09-14", "precip": 1.9}, {"date": "2024-10-05", "precip": 3.7},
    {"date": "2024-11-11", "precip": 4.9}, {"date": "2024-12-24", "precip": 5.6}
  ]},
  "params": [{"name": "brush", "select": {"type": "interval", "encodings": ["x"]}}],
  "layer": [
    {"mark": "bar", "encoding": {
      "x": {"timeUnit": "month", "field": "date", "type": "ordinal", "title": "Month"},
      "y": {"aggregate": "sum", "field": "precip", "type": "quantitative", "title": "Precipitation (in)"},
      "opacity": {"condition": {"param": "brush", "value": 1}, "value": 0.7}
    }},
    {"mark": {"type": "rule", "color": "firebrick", "size": 2}, "encoding": {
      "y": {"aggregate": "mean", "field": "precip", "type": "quantitative"}
    }}
  ]
}"##;

pub const NORMALIZED: &str = r##"{
  "data": {"values": [
    {"survey": "Onboarding", "answer": "Agree", "share": 62}, {"survey": "Onboarding", "answer": "Neutral", "share": 23}, {"survey": "Onboarding", "answer": "Disagree", "share": 15},
    {"survey": "Docs", "answer": "Agree", "share": 41}, {"survey": "Docs", "answer": "Neutral", "share": 30}, {"survey": "Docs", "answer": "Disagree", "share": 29},
    {"survey": "Support", "answer": "Agree", "share": 75}, {"survey": "Support", "answer": "Neutral", "share": 15}, {"survey": "Support", "answer": "Disagree", "share": 10}
  ]},
  "mark": "bar",
  "encoding": {
    "y": {"field": "survey", "type": "nominal", "title": null},
    "x": {"field": "share", "type": "quantitative", "stack": "normalize", "title": "Share of answers"},
    "color": {"field": "answer", "type": "nominal", "sort": ["Agree", "Neutral", "Disagree"], "scale": {"range": ["#4c78a8", "#bab0ac", "#e45756"]}},
    "order": {"field": "answer_order"}
  }
}"##;

pub const NEGATIVE: &str = r##"{
  "title": "Net change in headcount",
  "data": {"values": [{"dept": "Eng", "delta": 12}, {"dept": "Sales", "delta": -5}, {"dept": "Ops", "delta": 3}, {"dept": "Support", "delta": -8}, {"dept": "Design", "delta": 2}]},
  "mark": "bar",
  "encoding": {
    "x": {"field": "dept", "type": "nominal", "sort": "-y"},
    "y": {"field": "delta", "type": "quantitative"},
    "color": {"condition": {"test": "datum.delta < 0", "value": "#e45756"}, "value": "#4c78a8"}
  }
}"##;

pub const LOG: &str = r##"{
  "data": {"values": [{"n": 10, "ms": 0.4}, {"n": 100, "ms": 3.1}, {"n": 1000, "ms": 35}, {"n": 10000, "ms": 410}, {"n": 100000, "ms": 5200}]},
  "mark": {"type": "line", "point": true},
  "encoding": {
    "x": {"field": "n", "type": "quantitative", "scale": {"type": "log"}, "title": "Input size"},
    "y": {"field": "ms", "type": "quantitative", "scale": {"type": "log"}, "title": "Time (ms)"}
  }
}"##;

pub const MANY_SERIES: &str = r##"{
  "data": {"values": [
    {"c": "Alpha", "v": 5}, {"c": "Bravo", "v": 7}, {"c": "Charlie", "v": 3}, {"c": "Delta", "v": 8},
    {"c": "Echo", "v": 6}, {"c": "Foxtrot", "v": 2}, {"c": "Golf", "v": 9}, {"c": "Hotel", "v": 4},
    {"c": "India", "v": 1}, {"c": "Juliett", "v": 2}, {"c": "Kilo", "v": 3}, {"c": "Lima", "v": 5}
  ]},
  "mark": "bar",
  "encoding": {"x": {"field": "c", "type": "nominal"}, "y": {"field": "v", "type": "quantitative"}, "color": {"field": "c", "type": "nominal"}}
}"##;

pub const ALL: [(&str, &str); 17] = [
    ("grouped", GROUPED),
    ("stacked", STACKED),
    ("lines", LINES),
    ("scatter", SCATTER),
    ("donut", DONUT),
    ("pie-labels", PIE_LABELS),
    ("line-rule", LINE_RULE),
    ("horizontal", HORIZONTAL),
    ("histogram", HISTOGRAM),
    ("stacked-area", STACKED_AREA),
    ("heatmap", HEATMAP),
    ("bar-labels", BAR_LABELS),
    ("mean-rule", MEAN_RULE),
    ("normalized", NORMALIZED),
    ("negative", NEGATIVE),
    ("log", LOG),
    ("many-series", MANY_SERIES),
];

fn texts(scene: &VectorScene) -> Vec<&str> {
    scene
        .shapes
        .iter()
        .filter_map(|s| match s {
            VectorShape::Text(t) => Some(t.content.as_str()),
            _ => None,
        })
        .collect()
}

fn tooltips(scene: &VectorScene) -> Vec<&str> {
    scene
        .shapes
        .iter()
        .filter_map(|s| match s {
            VectorShape::Hotspot(h) => Some(h.tooltip.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn realistic_specs_draw() {
    for (name, src) in ALL {
        let d = draw(src, &mut Estimate).unwrap_or_else(|e| panic!("{name}: {e}"));
        let s = &d.scene;
        assert!(
            s.width > 100. && s.height > 100. && s.width < 3000. && s.height < 3000.,
            "{name}: {}x{}",
            s.width,
            s.height
        );
        assert!(!tooltips(s).is_empty(), "{name} has no tooltips");
        // Everything inside the scene.
        for shape in &s.shapes {
            let (x, y) = match shape {
                VectorShape::Rect(r) => (r.x, r.y),
                VectorShape::Circle(c) => (c.x, c.y),
                VectorShape::Text(t) => (t.x, t.y),
                VectorShape::Path(p) => p.start,
                VectorShape::Hotspot(h) => (h.x + h.w / 2., h.y + h.h / 2.),
            };
            assert!(
                x >= -1. && y >= -1. && x <= s.width + 1. && y <= s.height + 1.,
                "{name}: {shape:?} outside"
            );
        }
        if let Ok(dir) = std::env::var("VL_SVG_DIR") {
            std::fs::write(format!("{dir}/{name}.svg"), svg(s)).unwrap();
        }
    }
}

#[test]
fn kinds_and_contents() {
    let kind = |src| draw(src, &mut Estimate).unwrap().kind;
    assert_eq!(kind(GROUPED), "grouped bar chart");
    assert_eq!(kind(STACKED), "stacked bar chart");
    assert_eq!(kind(LINES), "line chart");
    assert_eq!(kind(SCATTER), "scatter plot");
    assert_eq!(kind(DONUT), "donut chart");
    assert_eq!(kind(HISTOGRAM), "histogram");
    assert_eq!(kind(HEATMAP), "heatmap");

    let grouped = draw(GROUPED, &mut Estimate).unwrap().scene;
    let t = texts(&grouped);
    for want in
        ["Revenue by quarter and region", "Q1", "Q4", "North", "Region", "Revenue ($K)", "Quarter"]
    {
        assert!(t.contains(&want), "missing {want}: {t:?}");
    }
    assert!(
        tooltips(&grouped).contains(&"region: West · quarter: Q4 · revenue: $115"),
        "{:?}",
        tooltips(&grouped)
    );

    let stacked = draw(STACKED, &mut Estimate).unwrap().scene;
    let t = texts(&stacked);
    // Sorted by total, biggest first.
    let teams: Vec<&&str> =
        t.iter().filter(|s| ["Platform", "Web", "Mobile", "Data"].contains(s)).collect();
    assert_eq!(teams, [&"Platform", &"Web", &"Mobile", &"Data"]);

    let lines = draw(LINES, &mut Estimate).unwrap().scene;
    let t = texts(&lines);
    assert!(t.contains(&"Monthly active users") && t.contains(&"2024, by platform"));
    assert!(t.iter().any(|s| s.ends_with('K')), "compact ticks: {t:?}");
    assert!(t.iter().any(|s| s.contains("Jan") || s.contains("Feb")), "month ticks: {t:?}");

    let donut = draw(DONUT, &mut Estimate).unwrap().scene;
    assert!(tooltips(&donut).iter().any(|t| t.contains("Test") && t.contains("22")));

    let rule = draw(LINE_RULE, &mut Estimate).unwrap().scene;
    assert!(texts(&rule).contains(&"SLO 220 ms"));
    let dashed =
        rule.shapes.iter().any(|s| matches!(s, VectorShape::Path(p) if p.paint.dash.is_some()));
    assert!(dashed);
}

#[test]
fn whats_left_out_falls_back_with_a_reason() {
    let reason = |src: &str| draw(src, &mut Estimate).err().unwrap_or_else(|| panic!("drew {src}"));
    assert_eq!(
        reason(r##"{"data":{"url":"x.csv"},"mark":"bar"}"##),
        "Data from a URL isn't drawn: only inline `data.values` is."
    );
    assert_eq!(
        reason(r##"{"facet":{"row":{"field":"a"}},"spec":{"mark":"bar"}}"##),
        "The chart uses small multiples (`facet`): not drawn yet."
    );
    assert_eq!(
        reason(
            r##"{"data":{"values":[{"a":1}]},"transform":[{"window":[{"op":"rank","as":"r"}]}],"mark":"bar"}"##
        ),
        "The chart uses the `window` transform: not drawn yet."
    );
    assert_eq!(reason("{nope"), "The spec isn't valid JSON.");
}

#[test]
fn hostile_input_stays_bounded() {
    let many: String = (0..6000).map(|i| format!("{{\"a\":{i}}}")).collect::<Vec<_>>().join(",");
    assert!(draw(&format!(r##"{{"data":{{"values":[{many}]}},"mark":"point","encoding":{{"x":{{"field":"a"}}}}}}"##), &mut Estimate).is_err());
    let cats: String =
        (0..3000).map(|i| format!("{{\"a\":\"c{i}\",\"b\":{i}}}")).collect::<Vec<_>>().join(",");
    let d = draw(
        &format!(r##"{{"data":{{"values":[{cats}]}},"mark":"bar","encoding":{{"x":{{"field":"a"}},"y":{{"field":"b","type":"quantitative"}},"color":{{"field":"a"}}}}}}"##),
        &mut Estimate,
    )
    .unwrap();
    assert!(d.scene.width <= 3000.);
    for src in [
        r##"{"data":{"values":[{"a":1e308,"b":-1e308}]},"mark":"line","encoding":{"x":{"field":"a","type":"quantitative"},"y":{"field":"b","type":"quantitative"}}}"##,
        r##"{"data":{"values":[{"a":"2024-01-01","b":null}]},"mark":"area","encoding":{"x":{"field":"a","type":"temporal"},"y":{"field":"b","type":"quantitative"}}}"##,
        r##"{"data":{"values":[{"a":1e300}]},"mark":"tick","encoding":{"x":{"field":"a","type":"temporal"}}}"##,
        r##"{"data":{"values":[{"a":-5}]},"mark":"point","encoding":{"x":{"field":"a","type":"quantitative","scale":{"type":"log"}}}}"##,
        r##"{"data":{"values":[{"a":0}]},"mark":"arc","encoding":{"theta":{"field":"a","type":"quantitative"}}}"##,
        r##"{"data":{"values":[]},"mark":"bar","encoding":{"x":{"field":"a"},"y":{"field":"b","type":"quantitative"}}}"##,
        r##"{"data":{"values":[{"🎉":"✨ ünïcödé label that is rather long indeed ✨","v":1}]},"mark":"bar","encoding":{"y":{"field":"🎉"},"x":{"field":"v","type":"quantitative"}}}"##,
        r##"{"data":{"values":[{"a":1}]},"mark":"text","encoding":{"text":{"field":"a"}},"width":1e30,"height":-5}"##,
        r##"{"mark":"rule","encoding":{"y":{"datum":3}}}"##,
        // Times with non-ASCII where digits belong (once a panic).
        r##"{"data":{"values":[{"d":"2024-01-01T12:30:05.12345é","v":1},{"d":"2024-01-01T12:00+1é1","v":2}]},"mark":"point","encoding":{"x":{"field":"d"},"y":{"field":"v"}}}"##,
        // Date-object parts far out of range.
        r##"{"data":{"values":[{"v":1}]},"transform":[{"filter":{"field":"v","lt":{"year":2020,"month":1e300,"hours":-1e300}}}],"mark":"point","encoding":{"x":{"field":"v","type":"quantitative"}}}"##,
        // Sums past f64's range.
        r##"{"data":{"values":[{"t":1e308,"c":"a"},{"t":1e308,"c":"b"},{"t":1,"c":"c"}]},"mark":"arc","encoding":{"theta":{"field":"t","type":"quantitative"},"color":{"field":"c"}}}"##,
        r##"{"data":{"values":[{"x":"a","v":1e308},{"x":"a","v":1e308},{"c":-1e308},{"c":1e308}]},"mark":"bar","encoding":{"x":{"field":"x"},"y":{"field":"v","type":"quantitative"},"color":{"field":"c","type":"quantitative"}}}"##,
        // Zero on a log scale.
        r##"{"data":{"values":[{"a":5},{"a":50}]},"mark":"point","encoding":{"x":{"field":"a","type":"quantitative","scale":{"type":"log","zero":true,"domain":[0,100]}}}}"##,
    ] {
        if let Ok(d) = draw(src, &mut Estimate) {
            assert!(d.scene.width.is_finite() && d.scene.height.is_finite(), "{src}");
            for shape in &d.scene.shapes {
                assert!(super::layout::finite(shape), "{src}: {shape:?}");
            }
        }
    }
}

#[test]
fn sizes_and_spec_size_are_capped() {
    // 500 categories, 200 px each: no wider than the plot's cap.
    let cats: String =
        (0..500).map(|i| format!("{{\"a\":\"c{i}\",\"b\":{i}}}")).collect::<Vec<_>>().join(",");
    let wide = draw(
        &format!(r##"{{"width":{{"step":200}},"data":{{"values":[{cats}]}},"mark":"bar","encoding":{{"x":{{"field":"a"}},"y":{{"field":"b","type":"quantitative"}}}}}}"##),
        &mut Estimate,
    )
    .unwrap();
    assert!(wide.scene.width < 3000., "{}", wide.scene.width);
    // Thousands of empty layers stop early instead of copying rows for each.
    let empty: String = (0..2000).map(|_| r#"{"layer":[]}"#).collect::<Vec<_>>().join(",");
    let err =
        draw(&format!(r##"{{"data":{{"values":[{{"a":1}}]}},"layer":[{empty}]}}"##), &mut Estimate)
            .err()
            .unwrap();
    assert!(err.contains("views and layers"), "{err}");
    // A log scale asked to start at zero still places its marks.
    let log = draw(
        r##"{"data":{"values":[{"a":5},{"a":50}]},"mark":"point","encoding":{"x":{"field":"a","type":"quantitative","scale":{"type":"log","zero":true}}}}"##,
        &mut Estimate,
    )
    .unwrap();
    assert_eq!(log.scene.shapes.iter().filter(|s| matches!(s, VectorShape::Circle(_))).count(), 2);
    // So does one given a domain from zero.
    let given = draw(
        r##"{"data":{"values":[{"a":5},{"a":50}]},"mark":"point","encoding":{"x":{"field":"a","type":"quantitative","scale":{"type":"log","domain":[0,100]}}}}"##,
        &mut Estimate,
    )
    .unwrap();
    assert_eq!(
        given.scene.shapes.iter().filter(|s| matches!(s, VectorShape::Circle(_))).count(),
        2
    );
}

#[test]
fn an_axis_title_of_null_hides_the_fields() {
    let d = draw(
        r##"{"data":{"values":[{"a":"x","b":1}]},"mark":"bar","encoding":{"x":{"field":"a","title":"Category","axis":{"title":null}},"y":{"field":"b","type":"quantitative","title":"Amount"}}}"##,
        &mut Estimate,
    )
    .unwrap();
    let t = texts(&d.scene);
    assert!(!t.contains(&"Category") && t.contains(&"Amount"), "{t:?}");
    // The axis's title is the axis's: tooltips keep the field's own.
    assert!(
        tooltips(&d.scene).iter().any(|t| t.starts_with("Category: x")),
        "{:?}",
        tooltips(&d.scene)
    );
}

/// Dark's colors for the tokens charts use.
fn dark(token: &str) -> u32 {
    match token {
        "text" => 0xe7e7ea,
        "text-muted" => 0xa1a1aa,
        "text-faint" => 0x6b6b76,
        "border" => 0x26262b,
        "border-strong" => 0x34343b,
        "code-bg" => 0x141417,
        "series-1" => 0x6ea8fe,
        "series-2" => 0xa3e635,
        "series-3" => 0xc084fc,
        "series-4" => 0xfbbf24,
        "series-5" => 0x4ade80,
        "series-6" => 0xf472b6,
        "series-7" => 0x2dd4bf,
        "series-8" => 0x94a3b8,
        _ => 0xff00ff,
    }
}

fn css(c: &Option<Color>) -> String {
    match c {
        None => "none".into(),
        Some(Color::Token(t)) => format!("#{:06x}", dark(t)),
        Some(Color::Faded((t, a))) => {
            format!("#{:06x}{:02x}", dark(t), (a.clamp(0., 1.) * 255.) as u32)
        }
        Some(Color::Rgba(c)) => format!("#{c:08x}"),
    }
}

fn svg(scene: &VectorScene) -> String {
    let mut out = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" font-family="-apple-system, sans-serif"><rect width="100%" height="100%" fill="#141417"/>"##,
        w = scene.width,
        h = scene.height
    );
    let paint = |p: &hal_sdk::VectorPaint| {
        let dash =
            p.dash.map(|(a, b)| format!(r##" stroke-dasharray="{a} {b}""##)).unwrap_or_default();
        format!(
            r##"fill="{}" stroke="{}" stroke-width="{}"{dash}"##,
            css(&p.fill),
            css(&p.stroke),
            p.stroke_width
        )
    };
    let mut hot = String::new();
    for s in &scene.shapes {
        match s {
            VectorShape::Rect(r) => {
                out += &format!(
                    r##"<rect x="{}" y="{}" width="{}" height="{}" rx="{}" {}/>"##,
                    r.x,
                    r.y,
                    r.w,
                    r.h,
                    r.radius,
                    paint(&r.paint)
                )
            }
            VectorShape::Circle(c) => {
                out += &format!(
                    r##"<circle cx="{}" cy="{}" r="{}" {}/>"##,
                    c.x,
                    c.y,
                    c.radius,
                    paint(&c.paint)
                )
            }
            VectorShape::Path(p) => {
                let mut d = format!("M{} {}", p.start.0, p.start.1);
                for seg in &p.segments {
                    match seg {
                        VectorSegment::LineTo((x, y)) => d += &format!(" L{x} {y}"),
                        VectorSegment::CubicTo(((a, b), (c, e), (x, y))) => {
                            d += &format!(" C{a} {b} {c} {e} {x} {y}")
                        }
                    }
                }
                if p.closed {
                    d += " Z";
                }
                out += &format!(
                    r##"<path d="{d}" {} stroke-linejoin="round" stroke-linecap="round"/>"##,
                    paint(&p.paint)
                );
            }
            VectorShape::Text(t) => {
                let anchor = match t.align {
                    VectorAlign::Start => "start",
                    VectorAlign::Center => "middle",
                    VectorAlign::End => "end",
                };
                let weight = if matches!(t.weight, Weight::Semibold | Weight::Bold) {
                    600
                } else if t.weight == Weight::Medium {
                    500
                } else {
                    400
                };
                let lines: Vec<&str> = t.content.lines().collect();
                let top = t.y - (lines.len() as f32 - 1.) * t.size * 1.25 / 2.;
                for (i, line) in lines.iter().enumerate() {
                    let esc = line.replace('&', "&amp;").replace('<', "&lt;");
                    out += &format!(
                        r##"<text x="{}" y="{}" font-size="{}" fill="{}" text-anchor="{anchor}" dominant-baseline="central" font-weight="{weight}">{esc}</text>"##,
                        t.x,
                        top + i as f32 * t.size * 1.25,
                        t.size,
                        css(&Some(t.color.clone()))
                    );
                }
            }
            VectorShape::Hotspot(h) => {
                hot += &format!(
                    r##"<rect x="{}" y="{}" width="{}" height="{}" fill="none" stroke="#ff00ff22" stroke-width="0.5"><title>{}</title></rect>"##,
                    h.x,
                    h.y,
                    h.w,
                    h.h,
                    h.tooltip.replace('&', "&amp;").replace('<', "&lt;")
                );
            }
        }
    }
    out + &hot + "</svg>"
}

/// Specs from a folder (`VL_SPEC_DIR`, `*.json`), drawn as SVGs beside
/// them, or why not: for looking at what models really write.
/// Run with `VL_SPEC_DIR=… cargo test -p diagrams -- --ignored --nocapture specs_in_a_folder`.
#[test]
#[ignore]
fn specs_in_a_folder() {
    let Ok(dir) = std::env::var("VL_SPEC_DIR") else { return };
    let mut paths: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths.iter().filter(|p| p.extension().is_some_and(|e| e == "json")) {
        let src = std::fs::read_to_string(path).unwrap();
        let start = std::time::Instant::now();
        let drawn = draw(&src, &mut Estimate);
        let took = start.elapsed();
        match drawn {
            Ok(d) => {
                std::fs::write(path.with_extension("svg"), svg(&d.scene)).unwrap();
                println!(
                    "{}: {} ({} shapes, {took:?})",
                    path.display(),
                    d.kind,
                    d.scene.shapes.len()
                );
            }
            Err(e) => println!("{}: not drawn: {e}", path.display()),
        }
    }
}
