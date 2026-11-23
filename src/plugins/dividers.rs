//! Split dividers: moving one, and finding the points where several meet.
//!
//! A plugin's splits each draw their own dividers (see `view::build_split`).
//! Where a divider of one split ends on a divider of another (the corner of
//! three panes, or the middle of four), the view puts one handle that drags
//! all of them: the dividers running up and down follow the pointer's x, the
//! ones running across follow its y. This module is the geometry, in window
//! pixels, without GPUI.

/// One divider of a split, as a line in window pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Divider {
    pub split: String,
    /// The divider after the split's `index`th child.
    pub index: usize,
    /// It runs up and down (between children side by side): `at` is its x,
    /// `from..to` its y extent. Otherwise it runs across: `at` is its y,
    /// `from..to` its x extent.
    pub upright: bool,
    pub at: f32,
    pub from: f32,
    pub to: f32,
}

/// A point where dividers running both ways meet, and every divider there.
#[derive(Clone, Debug, PartialEq)]
pub struct Junction {
    pub x: f32,
    pub y: f32,
    /// (split id, divider index), in the order they were found.
    pub dividers: Vec<(String, usize)>,
    /// Which ways a divider runs on from here.
    pub arms: Arms,
}

/// The directions dividers leave a junction in: four at a crossing, three
/// where one ends on another.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "one flag per direction")]
pub struct Arms {
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
}

/// The dividers of a split laid out in `bounds` (`[x, y, width, height]`):
/// one between each pair of children, `sizes` being their shares (summing
/// to 1). `horizontal`: the children sit side by side.
pub fn of_split(split: &str, horizontal: bool, sizes: &[f32], bounds: [f32; 4]) -> Vec<Divider> {
    let [x, y, w, h] = bounds;
    let mut edge = 0.;
    sizes
        .iter()
        .take(sizes.len().saturating_sub(1))
        .enumerate()
        .map(|(index, share)| {
            edge += share;
            let (at, from, to) = if horizontal {
                (x + w * edge, y, y + h)
            } else {
                (y + h * edge, x, x + w)
            };
            Divider {
                split: split.to_owned(),
                index,
                upright: horizontal,
                at,
                from,
                to,
            }
        })
        .collect()
}

/// Where dividers running both ways meet: one ends on (or at the end of)
/// another, `slack` px either way. A split's children sit just inside its
/// own dividers' borders, so the ends of a nested split's dividers are a
/// pixel or so off the line they meet.
pub fn junctions(dividers: &[Divider], slack: f32) -> Vec<Junction> {
    let near = |a: f32, b: f32| (a - b).abs() <= slack;
    let along = |v: f32, d: &Divider| v >= d.from - slack && v <= d.to + slack;
    let ends_on = |end: &Divider, line: &Divider| {
        (near(end.from, line.at) || near(end.to, line.at)) && along(end.at, line)
    };
    let mut out: Vec<Junction> = Vec::new();
    for upright in dividers.iter().filter(|d| d.upright) {
        for across in dividers.iter().filter(|d| !d.upright) {
            if !ends_on(across, upright) && !ends_on(upright, across) {
                continue;
            }
            let (x, y) = (upright.at, across.at);
            let ix = match out.iter().position(|j| near(j.x, x) && near(j.y, y)) {
                Some(ix) => ix,
                None => {
                    out.push(Junction {
                        x,
                        y,
                        dividers: Vec::new(),
                        arms: Arms::default(),
                    });
                    out.len() - 1
                }
            };
            let arms = &mut out[ix].arms;
            arms.up |= upright.from < y - slack;
            arms.down |= upright.to > y + slack;
            arms.left |= across.from < x - slack;
            arms.right |= across.to > x + slack;
            for d in [upright, across] {
                let key = (d.split.clone(), d.index);
                if !out[ix].dividers.contains(&key) {
                    out[ix].dividers.push(key);
                }
            }
        }
    }
    out
}

/// Moves the divider after child `index` to `at` (a share of the split's
/// length from its start), taking from or giving to the child after it. Each
/// of the two keeps at least `min` (a share too), or half of what they have
/// together if that's less. Returns false (and changes nothing) for an
/// index without a divider.
pub fn drag(sizes: &mut [f32], index: usize, at: f32, min: f32) -> bool {
    if index + 1 >= sizes.len() {
        return false;
    }
    let before: f32 = sizes[..index].iter().sum();
    let pair = sizes[index] + sizes[index + 1];
    let min = min.min(pair / 2.);
    let first = (at - before).clamp(min, pair - min);
    sizes[index] = first;
    sizes[index + 1] = pair - first;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(j: &Junction) -> Vec<(&str, usize)> {
        let mut keys: Vec<_> = j.dividers.iter().map(|(s, i)| (s.as_str(), *i)).collect();
        keys.sort();
        keys
    }

    /// `outer` side by side in 1000×600: a pane on the left, and on the right
    /// `right` (stacked), whose top child is `top` (side by side).
    fn nested() -> Vec<Divider> {
        let mut d = of_split("outer", true, &[0.4, 0.6], [0., 0., 1000., 600.]);
        // The right cell starts at x 400; its 1px border puts the child at 401.
        d.extend(of_split(
            "right",
            false,
            &[0.5, 0.5],
            [401., 0., 599., 600.],
        ));
        d.extend(of_split("top", true, &[0.5, 0.5], [401., 0., 599., 300.]));
        d
    }

    #[test]
    fn dividers_sit_at_the_running_total_of_the_shares() {
        let d = of_split("s", true, &[0.25, 0.25, 0.5], [100., 10., 400., 200.]);
        assert_eq!(d.len(), 2);
        assert_eq!((d[0].at, d[0].from, d[0].to), (200., 10., 210.));
        assert_eq!(d[1].at, 300.);
        assert!(d.iter().all(|d| d.upright));
        let d = of_split("s", false, &[0.5, 0.5], [0., 100., 300., 200.]);
        assert_eq!(
            (d[0].at, d[0].from, d[0].to, d[0].upright),
            (200., 0., 300., false)
        );
        assert!(of_split("s", true, &[1.], [0., 0., 10., 10.]).is_empty());
    }

    #[test]
    fn three_panes_meet_where_a_divider_ends_on_another() {
        let j = junctions(&nested(), 4.);
        // outer|right at (400, 300), and right's divider under top's at (700.5, 300).
        assert_eq!(j.len(), 2);
        assert_eq!((j[0].x, j[0].y), (400., 300.));
        assert_eq!(keys(&j[0]), [("outer", 0), ("right", 0)]);
        assert_eq!(keys(&j[1]), [("right", 0), ("top", 0)]);
        // Both are Ts: `outer` runs on up and down with `right` off to its
        // right; `right` runs on both ways with `top` above it.
        let t = |up, down, left, right| Arms { up, down, left, right };
        assert_eq!(j[0].arms, t(true, true, false, true));
        assert_eq!(j[1].arms, t(true, false, true, true));
    }

    #[test]
    fn four_panes_meet_with_every_divider_through_the_middle() {
        // Two columns, each split in two at the same height.
        let mut d = of_split("cols", true, &[0.5, 0.5], [0., 0., 800., 600.]);
        d.extend(of_split("left", false, &[0.5, 0.5], [0., 0., 400., 600.]));
        d.extend(of_split(
            "right",
            false,
            &[0.5, 0.5],
            [401., 0., 399., 600.],
        ));
        let j = junctions(&d, 4.);
        assert_eq!(j.len(), 1);
        assert_eq!(keys(&j[0]), [("cols", 0), ("left", 0), ("right", 0)]);
        let all = Arms { up: true, down: true, left: true, right: true };
        assert_eq!(j[0].arms, all);
    }

    #[test]
    fn dividers_that_only_come_close_dont_meet() {
        let mut d = of_split("cols", true, &[0.5, 0.5], [0., 0., 800., 600.]);
        // Stacked in the right column, but its divider stops short of the
        // left column's edge: a nested split further in.
        d.extend(of_split(
            "inner",
            false,
            &[0.5, 0.5],
            [420., 0., 380., 600.],
        ));
        assert!(junctions(&d, 4.).is_empty());
        // Parallel dividers never meet.
        let mut d = of_split("a", true, &[0.5, 0.5], [0., 0., 800., 300.]);
        d.extend(of_split("b", true, &[0.5, 0.5], [0., 301., 800., 300.]));
        assert!(junctions(&d, 4.).is_empty());
    }

    #[test]
    fn dragging_moves_one_divider_within_its_neighbors() {
        let mut sizes = [0.25, 0.25, 0.5];
        assert!(drag(&mut sizes, 1, 0.7, 0.05));
        assert!((sizes[1] - 0.45).abs() < 1e-6 && (sizes[2] - 0.3).abs() < 1e-6);
        assert_eq!(sizes[0], 0.25);
        // Stops `min` short of the next divider.
        assert!(drag(&mut sizes, 1, 2., 0.05));
        assert!((sizes[2] - 0.05).abs() < 1e-6);
        assert!(!drag(&mut sizes, 2, 0.5, 0.05));
    }
}
