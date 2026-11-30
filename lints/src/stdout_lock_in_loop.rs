use clippy_utils::diagnostics::span_lint_and_help;
use clippy_utils::is_in_test;
use clippy_utils::macros::root_macro_call;
use rustc_data_structures::fx::FxHashSet;
use rustc_hir::{Expr, ExprKind};
use rustc_lint::{LateContext, LateLintPass, declare_lint, impl_lint_pass};
use rustc_span::{Span, Symbol, sym};

use crate::util::in_loop;

declare_lint! {
    /// ### What it does
    ///
    /// Finds `print!`, `println!` and `std::io::stdout()` inside a loop.
    ///
    /// ### Why is this bad?
    ///
    /// Each one locks stdout again, and stdout flushes at every newline, so a loop that
    /// prints many lines makes a write call per line. Locking once and writing through a
    /// `BufWriter` makes one write per buffer.
    ///
    /// ### Example
    ///
    /// ```rust
    /// # let lines = ["a", "b"];
    /// for line in lines {
    ///     println!("{line}");
    /// }
    /// ```
    ///
    /// Use instead:
    ///
    /// ```rust
    /// # use std::io::Write as _;
    /// # let lines = ["a", "b"];
    /// let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    /// for line in lines {
    ///     writeln!(out, "{line}").ok();
    /// }
    /// ```
    pub STDOUT_LOCK_IN_LOOP,
    Warn,
    "stdout locked on every iteration of a loop"
}

/// One report per macro call, however many calls it expands to.
#[derive(Default)]
pub struct StdoutLockInLoop {
    reported: FxHashSet<Span>,
}

impl_lint_pass!(StdoutLockInLoop => [STDOUT_LOCK_IN_LOOP]);

impl<'tcx> LateLintPass<'tcx> for StdoutLockInLoop {
    fn check_expr(&mut self, cx: &LateContext<'tcx>, expr: &'tcx Expr<'tcx>) {
        let ExprKind::Call(callee, _) = expr.kind else { return };
        let ExprKind::Path(ref qpath) = callee.kind else { return };
        let Some(def_id) = cx.qpath_res(qpath, callee.hir_id).opt_def_id() else { return };
        let tcx = cx.tcx;
        let stdout = tcx.is_diagnostic_item(Symbol::intern("io_stdout"), def_id);
        let print = !stdout
            && tcx.crate_name(def_id.krate) == sym::std
            && tcx.item_name(def_id).as_str() == "_print";
        if !(stdout || print) || is_in_test(tcx, expr.hir_id) || !in_loop(cx, expr.hir_id) {
            return;
        }
        // Where the user wrote it: the outermost macro call (`println!`), or the call itself.
        let (span, what) = match root_macro_call(expr.span) {
            Some(call) => (call.span, format!("`{}!`", tcx.item_name(call.def_id))),
            None => (expr.span, "`io::stdout()`".to_owned()),
        };
        if !self.reported.insert(span) {
            return;
        }
        span_lint_and_help(
            cx,
            STDOUT_LOCK_IN_LOOP,
            span,
            format!("{what} inside a loop locks stdout, and writes it out, once per line"),
            None,
            "lock it once before the loop (`let mut out = std::io::stdout().lock();`, in a `BufWriter` for many lines) and `writeln!(out, ..)` inside it",
        );
    }
}
