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
    let chart = spec::parse(source).map_err(not_drawn)?;
    let (scene, kind) = layout::draw(&chart, m).map_err(not_drawn)?;
    Ok(Diagram { kind, scene })
}

/// Why a spec isn't drawn, as a sentence.
fn not_drawn(what: String) -> String {
    let mut chars = what.chars();
    let first = chars.next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
    let what = format!("{first}{}", chars.as_str());
    if what.ends_with('.')
        || what.contains(" isn't")
        || what.contains(" is more")
        || what.contains("there's")
    {
        format!("{}.", what.trim_end_matches('.'))
    } else {
        format!("{what} isn't drawn yet.")
    }
}

#[cfg(test)]
mod tests;
