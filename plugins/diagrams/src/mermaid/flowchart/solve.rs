//! Placing points on a line, each as near where it wants to be as its
//! weight says, with gaps between them: `x[right] - x[left] >= gap`.
//!
//! The layout's cross positions use it: one rank at a time while sweeping
//! (a single chain, where this is exact), then all ranks at once with each
//! subgraph's two sides as shared variables, so the subgraphs come out as
//! boxes nothing else enters.
//!
//! It's the "satisfy" half of VPSC (Dwyer, Marriott and Stuckey, "Fast
//! node overlap removal"): in an order that respects the constraints, each
//! variable's block absorbs the blocks that push it too hard, and a block
//! sits at its members' weighted mean. A last pass pushes anything still too
//! close, so every constraint holds unless they form a cycle (which a
//! consistent layout doesn't make).

pub(super) struct Con {
    pub left: usize,
    pub right: usize,
    pub gap: f32,
}

struct Block {
    vars: Vec<usize>,
    /// Sum of weights, and of weight × (want − offset): its place is their
    /// ratio.
    wsum: f32,
    wpos: f32,
    /// Constraints into it, some maybe from inside by now (dropped lazily).
    ins: Vec<usize>,
}

/// The places, and whether the constraints were free of cycles (else
/// those in one may not hold).
pub(super) fn solve(want: &[f32], weight: &[f32], cons: &[Con]) -> (Vec<f32>, bool) {
    let n = want.len();
    let mut ins: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut outs: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (k, c) in cons.iter().enumerate() {
        if c.left < n && c.right < n && c.left != c.right && c.gap.is_finite() {
            ins[c.right].push(k);
            outs[c.left].push(k);
        }
    }
    // An order where every constraint's left comes first.
    let mut indegree: Vec<usize> = ins.iter().map(Vec::len).collect();
    let mut ready: Vec<usize> = (0..n).filter(|&v| indegree[v] == 0).rev().collect();
    let mut order = Vec::with_capacity(n);
    while let Some(v) = ready.pop() {
        order.push(v);
        for &k in &outs[v] {
            let r = cons[k].right;
            indegree[r] -= 1;
            if indegree[r] == 0 {
                ready.push(r);
            }
        }
    }
    let acyclic = order.len();
    let mut ordered = vec![false; n];
    for &v in &order {
        ordered[v] = true;
    }
    order.extend((0..n).filter(|&v| !ordered[v]));

    let mut block_of: Vec<usize> = (0..n).collect();
    let mut offset = vec![0f32; n];
    let mut blocks: Vec<Block> = (0..n)
        .map(|v| {
            let w = weight.get(v).copied().filter(|w| w.is_finite()).unwrap_or(1.).max(1e-6);
            let want = if want[v].is_finite() { want[v] } else { 0. };
            Block { vars: vec![v], wsum: w, wpos: w * want, ins: ins[v].clone() }
        })
        .collect();
    let place = |blocks: &[Block], b: usize| blocks[b].wpos / blocks[b].wsum;
    let mut done = vec![false; n];
    for &v in &order {
        done[v] = true;
        loop {
            let b = block_of[v];
            let mut list = std::mem::take(&mut blocks[b].ins);
            list.retain(|&k| block_of[cons[k].left] != b);
            let mut worst: Option<(usize, f32)> = None;
            for &k in &list {
                let c = &cons[k];
                if !done[c.left] {
                    continue;
                }
                let left = place(&blocks, block_of[c.left]) + offset[c.left];
                let right = place(&blocks, b) + offset[c.right];
                let violation = left + c.gap - right;
                if violation > 1e-3 && worst.is_none_or(|(_, w)| violation > w) {
                    worst = Some((k, violation));
                }
            }
            blocks[b].ins = list;
            let Some((k, _)) = worst else { break };
            let c = &cons[k];
            let (l, r) = (block_of[c.left], b);
            // `r`'s variables, in `l`'s frame, sit `d` further along.
            let d = offset[c.left] + c.gap - offset[c.right];
            let (into, from, shift) =
                if blocks[l].vars.len() >= blocks[r].vars.len() { (l, r, d) } else { (r, l, -d) };
            let moved = std::mem::take(&mut blocks[from].vars);
            let moved_ins = std::mem::take(&mut blocks[from].ins);
            let (wsum, wpos) = (blocks[from].wsum, blocks[from].wpos);
            for &u in &moved {
                offset[u] += shift;
                block_of[u] = into;
            }
            let target = &mut blocks[into];
            target.vars.extend(moved);
            target.ins.extend(moved_ins);
            target.wsum += wsum;
            target.wpos += wpos - shift * wsum;
        }
    }
    let mut x: Vec<f32> = (0..n).map(|v| place(&blocks, block_of[v]) + offset[v]).collect();
    for &v in &order[..acyclic] {
        for &k in &ins[v] {
            let c = &cons[k];
            x[v] = x[v].max(x[c.left] + c.gap);
        }
    }
    (x, acyclic == n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chain(gaps: &[f32]) -> Vec<Con> {
        gaps.iter().enumerate().map(|(i, &gap)| Con { left: i, right: i + 1, gap }).collect()
    }

    #[test]
    fn a_chain_spreads_around_where_it_wants_to_be() {
        // All three want 0: they spread 10 apart, centred on it.
        let (x, _) = solve(&[0., 0., 0.], &[1., 1., 1.], &chain(&[10., 10.]));
        assert!((x[0] + 10.).abs() < 1e-3 && x[1].abs() < 1e-3 && (x[2] - 10.).abs() < 1e-3);
    }

    #[test]
    fn heavy_ones_move_less() {
        let (x, _) = solve(&[0., 0.], &[9., 1.], &chain(&[10.]));
        assert!((x[0] + 1.).abs() < 1e-3 && (x[1] - 9.).abs() < 1e-3, "{x:?}");
    }

    #[test]
    fn satisfied_constraints_leave_things_alone() {
        let (x, _) = solve(&[0., 50., 100.], &[1., 1., 1.], &chain(&[10., 10.]));
        assert_eq!(x, [0., 50., 100.]);
    }

    #[test]
    fn shared_variables_hold_across_chains() {
        // A box (vars 0 and 1, its sides) in two rows: in one row `2` must
        // be right of it, in the other `3` must be inside it.
        let cons = vec![
            Con { left: 0, right: 3, gap: 5. },
            Con { left: 3, right: 1, gap: 5. },
            Con { left: 1, right: 2, gap: 10. },
        ];
        let (x, acyclic) = solve(&[0., 0., 0., 40.], &[1e-3, 1e-3, 1., 1.], &cons);
        assert!(acyclic);
        assert!(x[3] - x[0] >= 5. - 1e-3 && x[1] - x[3] >= 5. - 1e-3);
        assert!(x[2] - x[1] >= 10. - 1e-3);
    }

    #[test]
    fn cycles_and_junk_do_not_panic() {
        let cons = vec![
            Con { left: 0, right: 1, gap: 5. },
            Con { left: 1, right: 0, gap: 5. },
            Con { left: 7, right: 0, gap: 1. },
            Con { left: 1, right: 1, gap: 1. },
            Con { left: 0, right: 1, gap: f32::NAN },
        ];
        let (x, acyclic) = solve(&[f32::NAN, 0.], &[1., f32::INFINITY], &cons);
        assert!(!acyclic);
        assert_eq!(x.len(), 2);
    }
}
