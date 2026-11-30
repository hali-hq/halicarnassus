//! Halicarnassus's own lints: performance patterns clippy has no rule for, which
//! blaze's lints found in this code (2026-11-30). A Dylint library, run with
//! `cargo dylint` (the rust-lint skill's lint.py runs it over the host and the
//! plugins). README.md says how to run, test and silence them.

#![feature(rustc_private)]
#![warn(unused_extern_crates)]

extern crate rustc_data_structures;
extern crate rustc_hir;
extern crate rustc_lint;
extern crate rustc_middle;
extern crate rustc_session;

extern crate rustc_span;

mod dyn_fn_in_loop;
mod hash_twice;
mod push_without_reserve;
mod stdout_lock_in_loop;
mod util;
mod vec_front_ops;

dylint_linting::dylint_library!();

#[expect(clippy::no_mangle_with_rust_abi, reason = "Dylint's loader calls it by this name and ABI")]
#[unsafe(no_mangle)]
pub fn register_lints(sess: &rustc_session::Session, lint_store: &mut rustc_lint::LintStore) {
    dylint_linting::init_config(sess);
    lint_store.register_lints(&[
        dyn_fn_in_loop::DYN_FN_IN_LOOP,
        hash_twice::HASH_TWICE,
        push_without_reserve::PUSH_WITHOUT_RESERVE,
        stdout_lock_in_loop::STDOUT_LOCK_IN_LOOP,
        vec_front_ops::VEC_FRONT_OPS,
    ]);
    lint_store.register_late_lint_pass(Box::new(|_| Box::new(dyn_fn_in_loop::DynFnInLoop)));
    lint_store.register_late_lint_pass(Box::new(|_| Box::<hash_twice::HashTwice>::default()));
    lint_store.register_late_lint_pass(Box::new(|_| {
        Box::<push_without_reserve::PushWithoutReserve>::default()
    }));
    lint_store.register_late_lint_pass(Box::new(|_| {
        Box::<stdout_lock_in_loop::StdoutLockInLoop>::default()
    }));
    lint_store.register_late_lint_pass(Box::new(|_| Box::new(vec_front_ops::VecFrontOps)));
}

#[test]
fn ui() {
    dylint_testing::ui_test(env!("CARGO_PKG_NAME"), "ui");
}
