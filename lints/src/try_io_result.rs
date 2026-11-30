// Ported from Trail of Bits' Dylint (https://github.com/trailofbits/dylint),
// examples/restriction/try_io_result/src/lib.rs at commit
// 98e6dcd89af4811246a4952d122cfc1f879e9a06.
// Copyright (c) 2021-2022 Trail of Bits. Licensed under Apache-2.0 OR MIT
// (third_party/dylint-LICENSE-APACHE, third_party/dylint-LICENSE-MIT).
// Modified for Halicarnassus: declared with rustc_lint's macros inside our library;
// `match_def_path` and the `IO_ERROR` path inlined from `dylint_internal`; test code skipped.

use clippy_utils::diagnostics::span_lint_and_help;
use clippy_utils::is_in_test;
use rustc_attr_ir::lang_items::LangItem;
use rustc_hir::{Expr, ExprKind, MatchSource};
use rustc_lint::{LateContext, LateLintPass, declare_lint, declare_lint_pass};
use rustc_middle::ty::{GenericArgKind, Ty, TyKind};
use rustc_span::sym;

use crate::util::match_def_path;

declare_lint! {
    /// ### What it does
    ///
    /// Checks for `?` operators applied to values of type `std::io::Result`.
    ///
    /// ### Why is this bad?
    ///
    /// Returning a `std::io::Result` could mean relevant context (e.g., files or paths involved) is
    /// lost. The problem is discussed under "Verbose IO errors" in Yoshua Wuyts' [Error Handling
    /// Survey].
    ///
    /// ### Known problems
    ///
    /// No interprocedural analysis is done. So if context is added by the caller, it will go
    /// unnoticed.
    ///
    /// ### Example
    ///
    /// ```rust
    /// # use std::fs::File;
    /// fn foo() -> anyhow::Result<()> {
    ///     let _ = File::open("/nonexistent")?;
    ///     Ok(())
    /// }
    /// ```
    ///
    /// Use instead:
    ///
    /// ```rust
    /// # use std::fs::File;
    /// use anyhow::Context;
    /// fn foo() -> anyhow::Result<()> {
    ///     let _ = File::open("/nonexistent").with_context(|| "could not open `/nonexistent`")?;
    ///     Ok(())
    /// }
    /// ```
    ///
    /// [Error Handling Survey]: https://blog.yoshuawuyts.com/error-handling-survey/
    pub TRY_IO_RESULT,
    Warn,
    "`?` operator applied to `std::io::Result`"
}

declare_lint_pass!(TryIoResult => [TRY_IO_RESULT]);

/// `dylint_internal::paths::IO_ERROR`.
const IO_ERROR: [&str; 4] = ["core", "io", "error", "Error"];

impl<'tcx> LateLintPass<'tcx> for TryIoResult {
    fn check_expr(&mut self, cx: &LateContext<'tcx>, expr: &'tcx Expr<'_>) {
        // Halicarnassus: a test's error says which test failed, which is context enough.
        if let ExprKind::Match(scrutinee, _, MatchSource::TryDesugar(_)) = expr.kind
            && !is_in_test(cx.tcx, expr.hir_id)
            && let ExprKind::Call(callee, [arg]) = scrutinee.kind
            && let ExprKind::Path(qpath) = callee.kind
            && cx.tcx.qpath_is_lang_item(qpath, LangItem::TryTraitBranch)
            && let arg_ty = cx.typeck_results().node_type(arg.hir_id)
            && is_io_result(cx, arg_ty)
            && let local_def_id = cx.tcx.hir_enclosing_body_owner(expr.hir_id)
            && let body = cx.tcx.hir_body_owned_by(local_def_id)
            && let body_ty = cx.typeck_results().expr_ty(body.value)
            // smoelius: If the body's return type is `std::io::Result`, do not flag, because the
            // return type cannot carry any additional information.
            && !is_io_result(cx, body_ty)
        {
            span_lint_and_help(
                cx,
                TRY_IO_RESULT,
                expr.span,
                "returning a `std::io::Result` could discard relevant context (e.g., files or \
                 paths involved)",
                None,
                "return a type that includes relevant context",
            );
        }
    }
}

fn is_io_result(cx: &LateContext<'_>, ty: Ty) -> bool {
    if let TyKind::Adt(def, substs) = ty.kind()
        && cx.tcx.is_diagnostic_item(sym::Result, def.did())
        && let [_, generic_arg] = substs.as_slice()
        && let GenericArgKind::Type(generic_arg_ty) = generic_arg.kind()
        && let TyKind::Adt(generic_arg_def, _) = generic_arg_ty.kind()
        && match_def_path(cx, generic_arg_def.did(), &IO_ERROR)
    {
        true
    } else {
        false
    }
}
