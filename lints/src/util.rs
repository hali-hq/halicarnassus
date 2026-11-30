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
