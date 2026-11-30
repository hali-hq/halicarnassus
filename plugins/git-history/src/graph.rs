//! The commit graph's lanes, worked out a row at a time as commits arrive
//! (newest first, in `--topo-order`). Pure: the plugin draws the rows.
//!
//! Each lane waits for one commit: the parent of the commit drawn last in
//! it. A commit takes the leftmost lane waiting for it (or a free one, for
//! a branch's tip); other lanes waiting for it end there, joined to it. Its
//! first parent then takes its lane, and each other parent (a merge) the
//! lane already waiting for it, or a new one.

/// The lanes as they stand between two rows.
#[derive(Clone, Debug, Default)]
pub struct Lanes {
    /// The commit each lane waits for; `None` is a free lane.
    slots: Vec<Option<String>>,
}

/// How to draw one commit's row of the graph.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    /// The lane the commit's dot is in.
    pub lane: usize,
    /// Per lane: a line from the row's top edge to its middle, and from
    /// its middle to its bottom edge.
    pub cells: Vec<(bool, bool)>,
    /// Lanes joined to the commit's lane by a line across the middle: a
    /// branch that ends here, or a merge's other parent.
    pub joins: Vec<usize>,
}

impl Row {
    /// How many lanes wide the row is.
    pub fn width(&self) -> usize {
        self.cells.len()
    }
}

impl Lanes {
    /// Place the next commit and say how to draw its row.
    pub fn next(&mut self, hash: &str, parents: &[String]) -> Row {
        let before: Vec<bool> = self.slots.iter().map(Option::is_some).collect();
        let waiting: Vec<usize> =
            (0..self.slots.len()).filter(|&i| self.slots[i].as_deref() == Some(hash)).collect();
        let lane = match waiting.first() {
            Some(&lane) => lane,
            None => self.free(),
        };
        let mut joins = Vec::with_capacity(waiting.len().saturating_sub(1));
        for &other in waiting.iter().skip(1) {
            self.slots[other] = None;
            joins.push(other);
        }
        self.slots[lane] = parents.first().cloned();
        for parent in parents.iter().skip(1) {
            let other = match self.slots.iter().position(|s| s.as_ref() == Some(parent)) {
                Some(other) => other,
                None => {
                    let other = self.free();
                    self.slots[other] = Some(parent.clone());
                    other
                }
            };
            if other != lane && !joins.contains(&other) {
                joins.push(other);
            }
        }
        let width = before.len().max(self.slots.len());
        let cells = (0..width)
            .map(|i| {
                let up = before.get(i).copied().unwrap_or(false);
                let down = self.slots.get(i).is_some_and(Option::is_some);
                (up, down)
            })
            .collect();
        while self.slots.last().is_some_and(Option::is_none) {
            self.slots.pop();
        }
        Row { lane, cells, joins }
    }

    /// The leftmost free lane, made if there's none.
    fn free(&mut self) -> usize {
        match self.slots.iter().position(Option::is_none) {
            Some(i) => i,
            None => {
                self.slots.push(None);
                self.slots.len() - 1
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(hashes: &[&str]) -> Vec<String> {
        hashes.iter().map(|h| (*h).to_owned()).collect()
    }

    #[test]
    fn a_straight_line_stays_in_one_lane() {
        let mut lanes = Lanes::default();
        let a = lanes.next("a", &p(&["b"]));
        assert_eq!(a, Row { lane: 0, cells: vec![(false, true)], joins: vec![] });
        let b = lanes.next("b", &p(&["c"]));
        assert_eq!(b.cells, vec![(true, true)]);
        let c = lanes.next("c", &[]);
        assert_eq!(c, Row { lane: 0, cells: vec![(true, false)], joins: vec![] });
    }

    #[test]
    fn a_merge_opens_a_lane_that_ends_where_the_branch_left() {
        // m merges x into a line: m → (a, x), x → a, a → root.
        let mut lanes = Lanes::default();
        let m = lanes.next("m", &p(&["a", "x"]));
        assert_eq!(m, Row { lane: 0, cells: vec![(false, true), (false, true)], joins: vec![1] });
        let x = lanes.next("x", &p(&["a"]));
        assert_eq!(x, Row { lane: 1, cells: vec![(true, true), (true, true)], joins: vec![] });
        // Both lanes wait for a: it takes the left one and the right ends.
        let a = lanes.next("a", &[]);
        assert_eq!(a, Row { lane: 0, cells: vec![(true, false), (true, false)], joins: vec![1] });
    }

    #[test]
    fn a_second_tip_takes_a_free_lane_and_lanes_are_reused() {
        let mut lanes = Lanes::default();
        lanes.next("t1", &p(&["a"]));
        let t2 = lanes.next("t2", &p(&["b"]));
        assert_eq!(t2.lane, 1);
        assert_eq!(t2.cells, vec![(true, true), (false, true)]);
        // a ends lane 0; b is still waited for in lane 1.
        let a = lanes.next("a", &[]);
        assert_eq!(a.cells, vec![(true, false), (true, true)]);
        // A new tip goes in the leftmost free lane.
        let t3 = lanes.next("t3", &p(&["b"]));
        assert_eq!(t3.lane, 0);
        let b = lanes.next("b", &[]);
        assert_eq!((b.lane, b.joins), (0, vec![1]));
    }

    #[test]
    fn a_merge_of_a_commit_already_waited_for_joins_that_lane() {
        let mut lanes = Lanes::default();
        lanes.next("t", &p(&["x"]));
        let m = lanes.next("m", &p(&["a", "x"]));
        assert_eq!((m.lane, m.joins), (1, vec![0]));
    }
}
