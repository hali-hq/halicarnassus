use clippy_utils::diagnostics::span_lint_and_then;
use clippy_utils::is_in_test;
use rustc_hir::def::{DefKind, Res};
use rustc_hir::{Expr, ExprKind, LoopSource, Node, QPath};
use rustc_lint::{LateContext, LateLintPass, declare_lint, declare_lint_pass};
use rustc_middle::ty;

use crate::util::enclosing_loop;

declare_lint! {
    /// ### What it does
    ///
    /// Finds a function parameter taken as `&dyn Fn..`, `&mut dyn FnMut..` or
    /// `Box<dyn Fn..>` and called inside a `for` or `while` loop, in a free function or an inherent
    /// method (a trait method may need `dyn` to stay object safe).
    ///
    /// ### Why is this bad?
    ///
    /// Every call goes through the vtable and can't be inlined. A generic
    /// `impl Fn(..)` parameter is called directly.
    ///
    /// ### Known problems
    ///
    /// `dyn` is sometimes chosen on purpose: recursion, or one copy of a big function
    /// instead of one per closure. Allow it there, with that reason.
    ///
    /// ### Example
    ///
    /// ```rust
    /// fn total(prices: &[u32], price: &dyn Fn(u32) -> u32) -> u32 {
    ///     let mut sum = 0;
    ///     for p in prices {
    ///         sum += price(*p);
    ///     }
    ///     sum
    /// }
    /// ```
    ///
    /// Use instead:
    ///
    /// ```rust
    /// fn total(prices: &[u32], price: impl Fn(u32) -> u32) -> u32 {
    ///     prices.iter().map(|p| price(*p)).sum()
    /// }
    /// ```
    pub DYN_FN_IN_LOOP,
    Warn,
    "a `dyn Fn` parameter called inside a loop"
}

declare_lint_pass!(DynFnInLoop => [DYN_FN_IN_LOOP]);

impl<'tcx> LateLintPass<'tcx> for DynFnInLoop {
    fn check_expr(&mut self, cx: &LateContext<'tcx>, expr: &'tcx Expr<'tcx>) {
        let ExprKind::Call(callee, _) = expr.kind else { return };
        let ExprKind::Path(QPath::Resolved(None, path)) = callee.kind else { return };
        let Res::Local(local) = path.res else { return };
        if expr.span.from_expansion() || !is_dyn_fn(cx.tcx, cx.typeck_results().expr_ty(callee)) {
            return;
        }
        let tcx = cx.tcx;
        // A parameter of the function itself, not of a closure in it.
        if !matches!(tcx.parent_hir_node(local), Node::Param(_)) {
            return;
        }
        let owner = tcx.hir_enclosing_body_owner(local);
        let inherent = match tcx.def_kind(owner) {
            DefKind::Fn => true,
            DefKind::AssocFn => matches!(
                tcx.def_kind(tcx.parent(owner.to_def_id())),
                DefKind::Impl { of_trait: false }
            ),
            _ => false,
        };
        if !inherent || is_in_test(tcx, expr.hir_id) {
            return;
        }
        // `for` and `while` go over data; a bare `loop` is usually a retry or event loop,
        // which runs too few times for the call to matter.
        let Some(lp) = enclosing_loop(cx, expr.hir_id) else { return };
        if matches!(lp.kind, ExprKind::Loop(_, _, LoopSource::Loop, _)) {
            return;
        }
        let name = path.segments.last().map_or_else(String::new, |s| s.ident.to_string());
        span_lint_and_then(
            cx,
            DYN_FN_IN_LOOP,
            expr.span,
            format!(
                "`{name}` is a `dyn Fn` parameter called inside a loop: every call goes through the vtable"
            ),
            |diag| {
                diag.span_note(tcx.hir_span(local), "the parameter");
                diag.help("take it as `impl Fn(..)` (a generic), unless `dyn` is on purpose (recursion, code size)");
            },
        );
    }
}

/// `dyn Fn*`, behind any number of references and boxes.
fn is_dyn_fn<'tcx>(tcx: ty::TyCtxt<'tcx>, mut t: ty::Ty<'tcx>) -> bool {
    loop {
        t = match t.kind() {
            ty::Ref(_, inner, _) => *inner,
            ty::Adt(..) if t.is_box() => t.expect_boxed_ty(),
            ty::Dynamic(preds, ..) => {
                return preds
                    .principal_def_id()
                    .is_some_and(|did| tcx.fn_trait_kind_from_def_id(did).is_some());
            }
            _ => return false,
        };
    }
}
