use std::ops::ControlFlow;

use clippy_utils::diagnostics::span_lint_and_then;
use clippy_utils::res::MaybeDef as _;
use clippy_utils::source::snippet;
use clippy_utils::visitors::for_each_expr;
use clippy_utils::{SpanlessEq, is_in_test, sym};
use rustc_data_structures::fx::FxHashSet;
use rustc_hir::def::Res;
use rustc_hir::{Block, Expr, ExprKind, HirId, Node, QPath, Stmt, StmtKind, UnOp};
use rustc_lint::{LateContext, LateLintPass, declare_lint, impl_lint_pass};
use rustc_span::{BytePos, SyntaxContext};

declare_lint! {
    /// ### What it does
    ///
    /// Finds a `HashMap`, `HashSet`, `BTreeMap` or `BTreeSet` looked up with a key
    /// (`get`, `get_mut`, `contains_key`, `contains`) and then changed with the
    /// same key (`insert`, `entry`, `remove`) later in the same block.
    ///
    /// ### Why is this bad?
    ///
    /// Each call hashes the key (or walks the tree) again. `entry`, or what
    /// `insert` and `remove` return, does it once.
    ///
    /// ### Known problems
    ///
    /// Not reported, because one lookup can't do the job or costs more:
    ///
    /// - `if !contains { insert }`: clippy's `map_entry` and `set_contains_or_insert`
    ///   report that shape.
    /// - A change that makes the key owned (`insert(key.to_owned(), ..)`): looking up
    ///   with the borrowed key first saves that allocation on a hit; `entry` can't.
    /// - Code in between that uses the collection, or its owner as a whole
    ///   (`self.compute()`): an `entry` held across it wouldn't borrow-check.
    /// - `get_mut`, then a `remove` of what it emptied.
    ///
    /// What's left can still be on a cold path; allow it there with a reason.
    ///
    /// ### Example
    ///
    /// ```rust
    /// # let mut m = std::collections::HashMap::<String, u32>::new(); let k = String::new();
    /// if m.get(&k).is_none() {
    ///     m.insert(k, 1);
    /// }
    /// ```
    ///
    /// Use instead:
    ///
    /// ```rust
    /// # let mut m = std::collections::HashMap::<String, u32>::new(); let k = String::new();
    /// m.entry(k).or_insert(1);
    /// ```
    pub HASH_TWICE,
    Warn,
    "a map or set looked up, then changed with the same key"
}

/// Reports each lookup once: an outer block sees every pair an inner one does.
#[derive(Default)]
pub struct HashTwice {
    reported: FxHashSet<HirId>,
}

impl_lint_pass!(HashTwice => [HASH_TWICE]);

const LOOKUPS: &[&str] = &["get", "get_mut", "contains_key", "contains"];
const CHANGES: &[&str] = &["insert", "entry", "remove"];

struct Op<'tcx> {
    call: &'tcx Expr<'tcx>,
    receiver: &'tcx Expr<'tcx>,
    key: &'tcx Expr<'tcx>,
    /// The key is made owned for this call (`key.to_owned()`): looking up first with the
    /// borrowed key saves that allocation when it's already there, which `entry` can't.
    owned: bool,
    method: &'static str,
}

/// A statement of a block or its tail expression.
#[derive(Clone, Copy)]
enum Part<'tcx> {
    Stmt(&'tcx Stmt<'tcx>),
    Tail(&'tcx Expr<'tcx>),
}

impl<'tcx> Part<'tcx> {
    fn each_expr<B>(
        self,
        cx: &LateContext<'tcx>,
        f: impl FnMut(&'tcx Expr<'tcx>) -> ControlFlow<B>,
    ) -> Option<B> {
        match self {
            Part::Stmt(s) => for_each_expr(cx.tcx, s, f),
            Part::Tail(e) => for_each_expr(cx.tcx, e, f),
        }
    }
}

impl<'tcx> LateLintPass<'tcx> for HashTwice {
    fn check_block(&mut self, cx: &LateContext<'tcx>, block: &'tcx Block<'tcx>) {
        if block.span.from_expansion() || is_in_test(cx.tcx, block.hir_id) {
            return;
        }
        let parts: Vec<Part<'tcx>> = block
            .stmts
            .iter()
            .filter(|s| !matches!(s.kind, StmtKind::Item(_)))
            .map(Part::Stmt)
            .chain(block.expr.map(Part::Tail))
            .collect();
        for (i, &part) in parts.iter().enumerate() {
            let mut lookups = Vec::new();
            part.each_expr(cx, |e| {
                if let Some(op) = parse(cx, e, LOOKUPS) {
                    lookups.push(op);
                }
                ControlFlow::<()>::Continue(())
            });
            for lookup in lookups {
                if self.reported.contains(&lookup.call.hir_id) {
                    continue;
                }
                let after = lookup.call.span.hi();
                let mut busy = false;
                let found = find_change(cx, &lookup, part, Some(after), &mut busy).or_else(|| {
                    parts[i + 1..]
                        .iter()
                        .find_map(|&p| find_change(cx, &lookup, p, None, &mut busy))
                });
                if let Some(Some(change)) = found
                    && !left_to_clippy(cx, &lookup, &change)
                {
                    self.reported.insert(lookup.call.hir_id);
                    report(cx, &lookup, &change);
                }
            }
        }
    }
}

/// `receiver.method(key, ..)` on one of the four collections, with `method` in `names`.
fn parse<'tcx>(
    cx: &LateContext<'tcx>,
    e: &'tcx Expr<'tcx>,
    names: &[&'static str],
) -> Option<Op<'tcx>> {
    let ExprKind::MethodCall(path, receiver, [key, ..], _) = e.kind else {
        return None;
    };
    if e.span.from_expansion() {
        return None;
    }
    let method = *names.iter().find(|n| path.ident.name.as_str() == **n)?;
    let ty = cx.typeck_results().expr_ty(receiver).peel_refs();
    if !matches!(
        ty.opt_diag_name(cx),
        Some(sym::HashMap | sym::HashSet | sym::BTreeMap | sym::BTreeSet)
    ) {
        return None;
    }
    let (key, owned) = peel_key(key);
    Some(Op { call: e, receiver: receiver.peel_borrows(), key, owned, method })
}

/// The key as written, without the borrows and conversions between a lookup's
/// `&key` and a change's `key.clone()`, and whether a conversion made it owned.
fn peel_key<'tcx>(mut e: &'tcx Expr<'tcx>) -> (&'tcx Expr<'tcx>, bool) {
    let mut owned = false;
    loop {
        e = match e.kind {
            ExprKind::AddrOf(_, _, inner) | ExprKind::Unary(UnOp::Deref, inner) => inner,
            ExprKind::MethodCall(path, receiver, [], _) => match path.ident.name.as_str() {
                "clone" | "to_owned" | "to_string" | "into" => {
                    owned = true;
                    receiver
                }
                "as_str" | "as_ref" => receiver,
                _ => return (e, owned),
            },
            _ => return (e, owned),
        };
    }
}

/// The first change with the lookup's receiver and key in `part` (only after `after`, when
/// given) that one lookup could do instead. `Some(None)`: stop looking, the first change
/// isn't one (another key, or the collection changed some other way first). `busy` carries
/// across parts whether the code in between needs the collection or its owner, which an
/// `entry` held across it would keep borrowed.
fn find_change<'tcx>(
    cx: &LateContext<'tcx>,
    lookup: &Op<'tcx>,
    part: Part<'tcx>,
    after: Option<BytePos>,
    busy: &mut bool,
) -> Option<Option<Op<'tcx>>> {
    part.each_expr(cx, |e| {
        if after.is_some_and(|after| e.span.lo() < after) {
            return ControlFlow::Continue(());
        }
        if let Some(change) = parse(cx, e, CHANGES)
            && same(cx, lookup.receiver, change.receiver)
        {
            if !same(cx, lookup.key, change.key)
                // Emptied out through `get_mut`, then dropped: the lookup was needed.
                || (lookup.method == "get_mut" && change.method == "remove")
                // `remove` takes the key borrowed, so it never needs the owned copy.
                || (change.method != "remove" && change.owned)
            {
                return ControlFlow::Break(None);
            }
            // The value is made while `entry` would hold the collection.
            if let ExprKind::MethodCall(_, _, [_, rest @ ..], _) = change.call.kind {
                *busy |= rest.iter().any(|a| uses_owner(cx, lookup, a));
            }
            return ControlFlow::Break((!*busy).then_some(change));
        }
        // Borrowed mutably some other way (`clear`, `retain`, passed on as `&mut`).
        if cx.typeck_results().expr_ty_adjusted(e).is_mutable_ptr()
            && same(cx, lookup.receiver, e.peel_borrows())
        {
            return ControlFlow::Break(None);
        }
        *busy |= touches_owner(cx, lookup, e);
        ControlFlow::Continue(())
    })
}

/// Whether `e` uses the collection, or the whole of the local it's a field of
/// (`self.compute()`, but not `self.other_field`, which a closure borrows on its own).
fn touches_owner(cx: &LateContext<'_>, lookup: &Op<'_>, e: &Expr<'_>) -> bool {
    if same(cx, lookup.receiver, e) {
        return true;
    }
    let mut root = lookup.receiver;
    while let ExprKind::Field(base, _) = root.kind {
        root = base;
    }
    matches!(
        (root.kind, e.kind),
        (ExprKind::Path(QPath::Resolved(None, a)), ExprKind::Path(QPath::Resolved(None, b)))
            if matches!(a.res, Res::Local(_)) && a.res == b.res
    ) && !matches!(
        cx.tcx.parent_hir_node(e.hir_id),
        Node::Expr(Expr { kind: ExprKind::Field(..), .. })
    )
}

fn uses_owner<'tcx>(cx: &LateContext<'tcx>, lookup: &Op<'tcx>, e: &'tcx Expr<'tcx>) -> bool {
    for_each_expr(cx.tcx, e, |e| {
        if touches_owner(cx, lookup, e) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })
    .is_some()
}

fn same(cx: &LateContext<'_>, a: &Expr<'_>, b: &Expr<'_>) -> bool {
    SpanlessEq::new(cx).deny_side_effects().eq_expr(SyntaxContext::root(), a, b)
}

/// `if (!)m.contains_key(&k) { m.insert(k, ..) }` and the same with a set: clippy's
/// `map_entry` and `set_contains_or_insert` report those.
fn left_to_clippy<'tcx>(cx: &LateContext<'tcx>, lookup: &Op<'tcx>, change: &Op<'tcx>) -> bool {
    if !matches!(lookup.method, "contains_key" | "contains") || change.method != "insert" {
        return false;
    }
    cx.tcx.hir_parent_iter(lookup.call.hir_id).any(|(_, node)| {
        if let rustc_hir::Node::Expr(e) = node
            && let ExprKind::If(cond, then, _) = e.kind
        {
            cond.span.contains(lookup.call.span) && then.span.contains(change.call.span)
        } else {
            false
        }
    })
}

fn report(cx: &LateContext<'_>, lookup: &Op<'_>, change: &Op<'_>) {
    let receiver = one_line(&snippet(cx, lookup.receiver.span, ".."));
    let key = one_line(&snippet(cx, lookup.key.span, ".."));
    span_lint_and_then(
        cx,
        HASH_TWICE,
        lookup.call.span,
        format!(
            "`{receiver}` hashes and looks up `{key}` twice: `{}` here, then `{}`",
            lookup.method, change.method
        ),
        |diag| {
            diag.span_note(change.call.span, "the second lookup");
            diag.help(match (lookup.method, change.method) {
                (_, "remove") => "use what `remove` returns instead of looking first",
                ("contains", "insert") => "`insert` returns whether the value was new",
                _ => "use the `entry` API, or what `insert` returns, to look up once",
            });
        },
    );
}

/// A snippet on one line (a receiver can be a chain over several).
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").replace(" .", ".")
}
