// Ported from Trail of Bits' Dylint (https://github.com/trailofbits/dylint),
// examples/general/non_local_effect_before_unhandled_error/src/rvalue_places.rs at commit
// 98e6dcd89af4811246a4952d122cfc1f879e9a06.
// Copyright (c) 2021-2022 Trail of Bits. Licensed under Apache-2.0 OR MIT
// (third_party/dylint-LICENSE-APACHE, third_party/dylint-LICENSE-MIT).
// Modified for Halicarnassus: none beyond this header.

use rustc_middle::mir::{
    Location, Place, Rvalue,
    visit::{PlaceContext, Visitor},
};

pub fn rvalue_places<'tcx>(rvalue: &Rvalue<'tcx>, location: Location) -> Vec<Place<'tcx>> {
    let mut visitor = RvaluePlacesVisitor { places: Vec::new() };
    visitor.visit_rvalue(rvalue, location);
    visitor.places
}

struct RvaluePlacesVisitor<'tcx> {
    places: Vec<Place<'tcx>>,
}

impl<'tcx> Visitor<'tcx> for RvaluePlacesVisitor<'tcx> {
    fn visit_place(&mut self, place: &Place<'tcx>, _context: PlaceContext, _location: Location) {
        self.places.push(*place);
    }
}
