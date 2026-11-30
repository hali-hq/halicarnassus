//! Halicarnassus's own lints: performance patterns clippy has no rule for, which
//! blaze's lints found in this code (2026-11-30), plus GPUI lints ported from Zed and
//! a few of Trail of Bits' Dylint examples. A Dylint library, run with `cargo dylint`
//! (the rust-lint skill's lint.py runs it over the host and the plugins). README.md
//! says how to run, test and silence them, and where each ported lint came from.

#![feature(rustc_private)]
#![warn(unused_extern_crates)]

extern crate rustc_abi;
extern crate rustc_ast;
extern crate rustc_attr_ir;
extern crate rustc_data_structures;
extern crate rustc_errors;
extern crate rustc_hir;
extern crate rustc_index;
extern crate rustc_lexer;
extern crate rustc_lint;
extern crate rustc_middle;
extern crate rustc_session;
extern crate rustc_span;

// Our own.
mod dyn_fn_in_loop;
mod hash_twice;
mod push_without_reserve;
mod stdout_lock_in_loop;
mod util;
mod vec_front_ops;

// From Zed (tooling/lints).
mod blocking_io_on_foreground;
mod entity_update_in_render;
mod notify_in_render;
mod owned_string_into_shared;
mod render_helpers;
mod shared_string_from_str_literal;

// From Trail of Bits' Dylint examples.
mod non_local_effect_before_unhandled_error;
mod nonexistent_path_in_comment;
mod try_io_result;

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
        blocking_io_on_foreground::BLOCKING_IO_ON_FOREGROUND,
        entity_update_in_render::ENTITY_UPDATE_IN_RENDER,
        notify_in_render::NOTIFY_IN_RENDER,
        owned_string_into_shared::OWNED_STRING_INTO_SHARED,
        shared_string_from_str_literal::SHARED_STRING_FROM_STR_LITERAL,
        non_local_effect_before_unhandled_error::NON_LOCAL_EFFECT_BEFORE_UNHANDLED_ERROR,
        nonexistent_path_in_comment::NONEXISTENT_PATH_IN_COMMENT,
        try_io_result::TRY_IO_RESULT,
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
    lint_store.register_late_lint_pass(Box::new(|_| {
        Box::new(blocking_io_on_foreground::BlockingIoOnForeground)
    }));
    lint_store.register_late_lint_pass(Box::new(|_| {
        Box::new(entity_update_in_render::EntityUpdateInRender)
    }));
    lint_store.register_late_lint_pass(Box::new(|_| Box::new(notify_in_render::NotifyInRender)));
    lint_store.register_late_lint_pass(Box::new(|_| {
        Box::new(owned_string_into_shared::OwnedStringIntoShared)
    }));
    lint_store.register_late_lint_pass(Box::new(|_| {
        Box::new(shared_string_from_str_literal::SharedStringFromStrLiteral)
    }));
    lint_store.register_late_lint_pass(Box::new(|_| {
        Box::new(non_local_effect_before_unhandled_error::NonLocalEffectBeforeUnhandledError::new())
    }));
    lint_store.register_late_lint_pass(Box::new(|_| {
        Box::<nonexistent_path_in_comment::NonexistentPathInComment>::default()
    }));
    lint_store.register_late_lint_pass(Box::new(|_| Box::new(try_io_result::TryIoResult)));
}

#[cfg(test)]
mod tests {
    use std::io::BufReader;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use cargo_metadata::Message;

    /// Builds the stand-in `gpui` crate in `test_fixture/` (adapted from Zed's
    /// tooling/lints, see README.md) and returns the rustc flags that let the UI tests
    /// `use gpui::..` without the real GPUI.
    fn gpui_fixture_rustc_flags() -> Vec<String> {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let target_dir = manifest_dir.join("target/test_fixture");
        let mut child = Command::new("cargo")
            .args(["build", "--quiet", "--message-format=json", "--package", "gpui"])
            .arg("--target-dir")
            .arg(&target_dir)
            .current_dir(manifest_dir.join("test_fixture"))
            .stdout(Stdio::piped())
            .spawn()
            .expect("failed to run cargo build for the gpui fixture");
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        // Cargo leaves only a metadata stub in the rlib now, and puts each crate in its
        // own folder, so the tests (which stop after metadata) get each crate's `.rmeta`
        // and folder. `gpui_shared_string` is found through `-Ldependency`.
        let mut flags = Vec::new();
        for message in Message::parse_stream(stdout) {
            let Ok(Message::CompilerArtifact(artifact)) = message else { continue };
            let Some(rmeta) = artifact.filenames.iter().find(|f| f.extension() == Some("rmeta"))
            else {
                continue;
            };
            let rmeta: PathBuf = rmeta.clone().into_std_path_buf();
            if artifact.target.name == "gpui" {
                flags.push(format!("--extern=gpui={}", rmeta.display()));
            }
            let folder = rmeta.parent().expect("the .rmeta is in a folder");
            flags.push(format!("-Ldependency={}", folder.display()));
        }
        assert!(
            child.wait().is_ok_and(|status| status.success()),
            "the gpui fixture failed to build"
        );
        assert!(
            flags.iter().any(|flag| flag.starts_with("--extern=gpui=")),
            "cargo reported no .rmeta for the gpui fixture"
        );
        flags
    }

    #[test]
    fn ui() {
        // An absolute path: compiletest replaces the folder's path with `$DIR` in the
        // output, and a bare "ui" would turn `gpui` into `gp$DIR` as well.
        dylint_testing::ui::Test::src_base(
            env!("CARGO_PKG_NAME"),
            Path::new(env!("CARGO_MANIFEST_DIR")).join("ui"),
        )
        .rustc_flags(gpui_fixture_rustc_flags())
        .run();
    }
}
