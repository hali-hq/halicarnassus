use rustc_hir::{Expr, ExprKind, HirId, Node};
use rustc_lint::LateContext;

/// The innermost loop `id` runs in, within its own function. A closure doesn't end
/// the search: one written inside a loop is usually called there.
pub fn enclosing_loop<'tcx>(cx: &LateContext<'tcx>, id: HirId) -> Option<&'tcx Expr<'tcx>> {
    for (_, node) in cx.tcx.hir_parent_iter(id) {
        match node {
            Node::Expr(e) if matches!(e.kind, ExprKind::Loop(..)) => return Some(e),
            Node::Item(_) | Node::ImplItem(_) | Node::TraitItem(_) => return None,
            _ => {}
        }
    }
    None
}

pub fn in_loop(cx: &LateContext<'_>, id: HirId) -> bool {
    enclosing_loop(cx, id).is_some()
}

/// Whether `did`'s full definition path is `syms` (crate first), as
/// `["core", "result", "Result", "unwrap"]`. Copied from Trail of Bits' `dylint_internal`
/// (internal/src/match_def_path.rs at 98e6dcd8, Apache-2.0 OR MIT), which took it from
/// `clippy_utils` before clippy removed it; inlined so the lints ported from Dylint's
/// examples don't pull in that crate.
pub fn match_def_path(cx: &LateContext<'_>, did: rustc_hir::def_id::DefId, syms: &[&str]) -> bool {
    let path = cx.get_def_path(did);
    syms.iter().map(|x| rustc_span::Symbol::intern(x)).eq(path.iter().copied())
}
