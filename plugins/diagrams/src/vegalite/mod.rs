//! ```` ```vega-lite ```` blocks: charts from a Vega-Lite spec (JSON).
//!
//! A subset, read the way models write it ([`spec`] says what's in it):
//! inline data, the common marks (bars, lines, areas, dots, pies and
//! donuts, rules, ticks, text, heatmap cells), with stacking, grouping,
//! aggregates, bins, time units, sorting and layers. Anything that would
//! change what the chart says and isn't read falls back to the source with
//! a note naming it.
//!
//! The look follows the dataviz skill in theme colors: thin bars rounded
//! at their data end, 2 px lines, hairline gridlines, a legend for two
//! series or more, and a tooltip on every mark.

mod data;
mod encode;
mod format;
mod layout;
mod marks;
mod scale;
mod spec;

use crate::diagram::{Diagram, Drawn, Measure};

pub fn draw(source: &str, m: &mut dyn Measure) -> Drawn {
    draw_in(source, None, m)
}

pub fn draw_in(source: &str, target_width: Option<f32>, m: &mut dyn Measure) -> Drawn {
    let chart = spec::parse(source).map_err(not_drawn)?;
    let titled = chart.title.as_deref().is_some_and(|t| !t.trim().is_empty())
        || !chart.metrics.is_empty()
        || chart.concat.as_ref().is_some_and(|(_, children)| {
            children.first().and_then(|c| c.title.as_deref()).is_some_and(|t| !t.trim().is_empty())
        });
    let (scene, kind) = layout::draw(&chart, target_width, m).map_err(not_drawn)?;
    Ok(Diagram { kind, scene, titled, is_chart: true })
}

/// Why a spec isn't drawn, as a sentence. Errors are either sentences
/// (ending in `.`: "The spec isn't valid JSON.") or name what isn't read
/// ("small multiples (`facet`)").
fn not_drawn(what: String) -> String {
    if what.ends_with('.') { what } else { format!("The chart uses {what}: not drawn yet.") }
}

#[cfg(test)]
mod tests;
