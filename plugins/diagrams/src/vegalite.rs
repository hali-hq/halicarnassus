//! ```` ```vega-lite ```` blocks: charts from a Vega-Lite spec (JSON).
//!
//! Not drawn yet (T-xmkb): the block shows as source with a note.

use crate::diagram::{Drawn, Measure};

pub fn draw(source: &str, _m: &mut dyn Measure) -> Drawn {
    if hal_sdk::json::Value::parse(source).is_none() {
        return Err("The spec isn't valid JSON.".into());
    }
    Err("Vega-Lite charts aren't drawn yet.".into())
}
