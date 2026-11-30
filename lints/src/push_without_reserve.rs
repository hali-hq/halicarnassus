use std::ops::ControlFlow;

use clippy_utils::diagnostics::span_lint_and_then;
use clippy_utils::higher::{ForLoop, VecInitKind, get_vec_init_kind};
use clippy_utils::is_in_test;
use clippy_utils::source::snippet;
use clippy_utils::ty::implements_trait;
use clippy_utils::visitors::{for_each_expr, is_local_used};
use rustc_hir::def::Res;
use rustc_hir::def_id::DefId;
use rustc_hir::{
    BindingMode, Block, Expr, ExprKind, HirId, MatchSource, Mutability, PatKind, QPath, Stmt,
    StmtKind,
};
use rustc_lint::{LateContext, LateLintPass, declare_lint, impl_lint_pass};
use rustc_span::sym;

declare_lint! {
    /// ### What it does
    ///
    /// Finds a `Vec` made empty (`Vec::new()`, `vec![]`, `Vec::default()`) and then
    /// pushed to exactly once per iteration of the `for` loop right after it, when that
    /// loop's iterator knows its length up front (`ExactSizeIterator`) and nothing
    /// leaves the loop early.
    ///
    /// ### Why is this bad?
    ///
    /// The final length is known before the first push, but the vector grows by
    /// doubling: several reallocations and copies instead of one allocation.
    ///
    /// ### Example
    ///
    /// ```rust
    /// # let items = vec![1, 2, 3];
    /// let mut out = Vec::new();
    /// for x in &items {
    ///     out.push(x * 2);
    /// }
    /// ```
    ///
    /// Use instead:
    ///
    /// ```rust
    /// # let items = vec![1, 2, 3];
    /// let mut out = Vec::with_capacity(items.len());
    /// for x in &items {
    ///     out.push(x * 2);
    /// }
    /// // or: let out: Vec<_> = items.iter().map(|x| x * 2).collect();
    /// ```
    pub PUSH_WITHOUT_RESERVE,
    Warn,
    "a Vec made empty, then pushed to once per iteration of a loop of known length"
}

#[derive(Default)]
pub struct PushWithoutReserve {
    /// `core::iter::ExactSizeIterator`, looked up once (it has no diagnostic item).
    exact_size: Option<Option<DefId>>,
}

impl_lint_pass!(PushWithoutReserve => [PUSH_WITHOUT_RESERVE]);

impl<'tcx> LateLintPass<'tcx> for PushWithoutReserve {
    fn check_block(&mut self, cx: &LateContext<'tcx>, block: &'tcx Block<'tcx>) {
        if block.span.from_expansion() || is_in_test(cx.tcx, block.hir_id) {
            return;
        }
        for (i, stmt) in block.stmts.iter().enumerate() {
            let StmtKind::Let(local) = stmt.kind else { continue };
            let (Some(init), PatKind::Binding(BindingMode(_, Mutability::Mut), id, name, None)) =
                (local.init, local.pat.kind)
            else {
                continue;
            };
            if !matches!(get_vec_init_kind(cx, init), Some(VecInitKind::New | VecInitKind::Default))
            {
                continue;
            }
            // The first statement after it that uses the vector must be the loop.
            let rest = &block.stmts[i + 1..];
            let Some(user) = rest.iter().find(|s| is_local_used(cx, *s, id)) else { continue };
            let Some((iter, for_loop)) = for_loop(user) else { continue };
            let exact_size = *self.exact_size.get_or_insert_with(|| exact_size_trait(cx));
            let Some(exact_size) = exact_size else { return };
            if !implements_trait(cx, cx.typeck_results().expr_ty(iter), exact_size, &[]) {
                continue;
            }
            let Some(push) = single_push(cx, for_loop.body, id) else { continue };
            span_lint_and_then(
                cx,
                PUSH_WITHOUT_RESERVE,
                local.span,
                format!(
                    "`{name}` is made empty, then pushed to once per item of `{}`, whose length is known \
                     before the loop starts: it reallocates as it grows",
                    snippet(cx, for_loop.arg.span, "..")
                ),
                |diag| {
                    diag.span_note(push.span, "pushed here, once per iteration");
                    diag.help("make it with `Vec::with_capacity(..)` of the loop's length, or `collect` instead of the loop");
                },
            );
        }
    }
}

/// The statement as a `for` loop, with the `IntoIterator::into_iter(..)` call its
/// desugaring iterates (whose type says whether the length is known).
fn for_loop<'tcx>(stmt: &'tcx Stmt<'tcx>) -> Option<(&'tcx Expr<'tcx>, ForLoop<'tcx>)> {
    let (StmtKind::Expr(e) | StmtKind::Semi(e)) = stmt.kind else { return None };
    let for_loop = ForLoop::hir(e)?;
    let ExprKind::DropTemps(inner) = e.kind else { return None };
    let ExprKind::Match(iter, _, MatchSource::ForLoopDesugar) = inner.kind else { return None };
    Some((iter, for_loop))
}

/// The loop body's one `v.push(..)`, when it's a statement of the body itself (so it runs
/// every iteration), the only push to `v`, and nothing leaves an iteration early.
fn single_push<'tcx>(
    cx: &LateContext<'tcx>,
    body: &'tcx Expr<'tcx>,
    id: HirId,
) -> Option<&'tcx Expr<'tcx>> {
    let ExprKind::Block(block, _) = body.kind else { return None };
    let is_push = |e: &Expr<'_>| {
        matches!(e.kind, ExprKind::MethodCall(path, receiver, [_], _)
            if path.ident.name.as_str() == "push"
                && matches!(receiver.kind, ExprKind::Path(QPath::Resolved(None, p)) if p.res == Res::Local(id)))
    };
    let top: Vec<&Expr<'_>> = block
        .stmts
        .iter()
        .filter_map(|s| match s.kind {
            StmtKind::Semi(e) | StmtKind::Expr(e) => Some(e),
            _ => None,
        })
        .chain(block.expr)
        .filter(|e| is_push(e))
        .collect();
    let [push] = top[..] else { return None };
    let mut pushes = 0;
    let leaves = for_each_expr(cx.tcx, body, |e| {
        if is_push(e) {
            pushes += 1;
        }
        match e.kind {
            ExprKind::Break(..) | ExprKind::Continue(_) | ExprKind::Ret(_) => {
                ControlFlow::Break(())
            }
            ExprKind::Match(_, _, MatchSource::TryDesugar(_)) => ControlFlow::Break(()),
            _ => ControlFlow::Continue(()),
        }
    });
    (leaves.is_none() && pushes == 1).then_some(push)
}

fn exact_size_trait(cx: &LateContext<'_>) -> Option<DefId> {
    let tcx = cx.tcx;
    let core = tcx.crates(()).iter().copied().find(|&c| tcx.crate_name(c) == sym::core)?;
    tcx.traits(core).iter().copied().find(|&d| tcx.item_name(d).as_str() == "ExactSizeIterator")
}
