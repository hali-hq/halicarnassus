//! The tiling layout's tests, a file per concern like the code. Helpers that
//! tests in more than one file use live here; the rest sit with their tests.

use super::*;

mod drag;
mod focus;
mod focus_mode;
mod ghost;
mod minimised;
mod open;
mod persist;
mod picker;
mod presets;
mod released;
mod resize;
mod sizes;
mod tabs;
mod tree;
mod undo;
mod unsaved;

fn ids(t: &Tiling) -> Vec<u32> {
    let mut out = Vec::new();
    t.root.pane_ids(&mut out);
    out
}

fn conv(id: u32) -> Pane {
    Pane::new(id, format!("thread:t{id}"))
}

fn sizes(t: &Tiling) -> Vec<Vec<f32>> {
    t.shape()
        .into_iter()
        .filter_map(|n| match n {
            Node::Split(_, s) => Some(s),
            Node::Pane(_) => None,
        })
        .collect()
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-4
}

/// Every pane's place, to check the ghost never moves them.
fn layout(t: &Tiling) -> Vec<(u32, [f32; 4])> {
    t.root.rects()
}

fn beside(target: u32, axis: Axis, before: bool) -> Option<Spot> {
    Some(Spot::Beside { target, axis, before })
}

/// A pane with tabs "a".."e" (from `shows`), showing `at`.
fn tabbed(shows: &[&str], at: usize) -> Pane {
    let mut p = Pane::new(3, shows[0]);
    for show in &shows[1..] {
        p.add_tab(show);
    }
    assert!(p.switch_tab(at) || at == shows.len() - 1);
    p
}

fn shows(t: &Tiling) -> Vec<String> {
    ids(t).iter().map(|id| t.root.pane(*id).unwrap().show.clone()).collect()
}

fn arrangement_of(t: &Tiling) -> Arrangement {
    t.root.arrangement()
}
