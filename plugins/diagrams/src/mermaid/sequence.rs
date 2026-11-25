//! `sequenceDiagram`: participants, messages, notes and boxes over time.
//!
//! Not drawn yet (T-vape): the block shows as source with a note.

use crate::diagram::{Drawn, Measure};

pub fn draw(_source: &str, _m: &mut dyn Measure) -> Drawn {
    Err("Sequence diagrams aren't drawn yet.".into())
}
