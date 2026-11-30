use clippy_utils::diagnostics::span_lint_and_help;
use clippy_utils::res::MaybeDef as _;
use clippy_utils::{is_in_test, is_integer_literal, sym};
use rustc_hir::def::Res;
use rustc_hir::{Expr, ExprKind, QPath};
use rustc_lint::{LateContext, LateLintPass, declare_lint, declare_lint_pass};

use crate::util::enclosing_loop;

declare_lint! {
    /// ### What it does
    ///
    /// Finds `v.remove(0)` and `v.insert(0, x)` inside a loop, on a `Vec` that lives
    /// across its iterations (one made inside the loop is new each time).
    ///
    /// ### Why is this bad?
    ///
    /// Each call moves every other element one place, so the loop is quadratic.
    /// A `VecDeque` takes from and adds to the front in constant time.
    ///
    /// ### Example
    ///
    /// ```rust
    /// # let mut queue = vec![1, 2, 3];
    /// while !queue.is_empty() {
    ///     let next = queue.remove(0);
    /// }
    /// ```
    ///
    /// Use instead:
    ///
    /// ```rust
    /// # let mut queue = std::collections::VecDeque::from([1, 2, 3]);
    /// while let Some(next) = queue.pop_front() {}
    /// ```
    pub VEC_FRONT_OPS,
    Warn,
    "`remove(0)` or `insert(0, ..)` on a Vec inside a loop"
}

declare_lint_pass!(VecFrontOps => [VEC_FRONT_OPS]);

impl<'tcx> LateLintPass<'tcx> for VecFrontOps {
    fn check_expr(&mut self, cx: &LateContext<'tcx>, expr: &'tcx Expr<'tcx>) {
        let ExprKind::MethodCall(path, receiver, args, _) = expr.kind else { return };
        let call = match (path.ident.name.as_str(), args) {
            ("remove", [index]) if is_integer_literal(index, 0) => "remove(0)",
            ("insert", [index, _]) if is_integer_literal(index, 0) => "insert(0, ..)",
            _ => return,
        };
        if expr.span.from_expansion()
            || !cx.typeck_results().expr_ty(receiver).peel_refs().is_diag_item(cx, sym::Vec)
            || is_in_test(cx.tcx, expr.hir_id)
        {
            return;
        }
        let Some(lp) = enclosing_loop(cx, expr.hir_id) else { return };
        // A vector made inside the loop is new each iteration: no quadratic cost.
        if let ExprKind::Path(QPath::Resolved(None, path)) = receiver.peel_borrows().kind
            && let Res::Local(local) = path.res
            && lp.span.contains(cx.tcx.hir_span(local))
        {
            return;
        }
        span_lint_and_help(
            cx,
            VEC_FRONT_OPS,
            expr.span,
            format!("`{call}` on a `Vec` inside a loop moves every other element each time"),
            None,
            "a `VecDeque` adds to and takes from the front in constant time (`push_front`, `pop_front`)",
        );
    }
}
