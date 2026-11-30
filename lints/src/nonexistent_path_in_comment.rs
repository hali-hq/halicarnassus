// Ported from Trail of Bits' Dylint (https://github.com/trailofbits/dylint),
// examples/supplementary/nonexistent_path_in_comment/src/lib.rs at commit
// 98e6dcd89af4811246a4952d122cfc1f879e9a06.
// Copyright (c) 2021-2022 Trail of Bits. Licensed under Apache-2.0 OR MIT
// (third_party/dylint-LICENSE-APACHE, third_party/dylint-LICENSE-MIT).
// Modified for Halicarnassus: declared with rustc_lint's macros inside our library;
// `cargo metadata` runs once per directory, and only for a path that isn't found beside
// the file, rather than once per comment; absolute paths, word lists like `a/b/c` and
// prose around a path (`NAME=3:` prefixes, a closing full stop) are left out
// (`is_repo_path_like`); paths from the repository's root count too (`roots`); only `.rs`
// files are read, not ones `include_str!` brings in.

use cargo_metadata::MetadataCommand;
use clippy_utils::diagnostics::span_lint_and_help;
use regex::Regex;
use rustc_data_structures::fx::FxHashMap;
use rustc_lexer::{DocStyle, FrontmatterAllowed, TokenKind, tokenize};
use rustc_lint::{LateContext, LateLintPass, declare_lint, impl_lint_pass};
use rustc_span::{BytePos, FileName, Span, SyntaxContext};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

declare_lint! {
    /// ### What it does
    ///
    /// This lint checks code comments, including both line comments (using `//`) and block comments
    /// (`/*...*/`) for file path references. It then validates that the referenced files exist
    /// either relative to the source file's directory or relative to the workspace root. When a
    /// file path reference does not point to an existing file, the lint emits a warning.
    ///
    /// ### Why is this bad?
    ///
    /// References to nonexistent files in comments can be misleading:
    ///
    /// - They clutter the code with outdated or inaccurate references.
    /// - They may cause confusion among developers who are trying to trace implementation details
    ///   or documentation.
    ///
    /// Halicarnassus checks only paths that read as files in the repository: relative to
    /// the comment (`./`, `../`) or with a file extension, and not absolute. They may
    /// also be relative to the repository's root (the folder with `.git`). Word lists
    /// like `enter/up/down` and machine paths like `/tmp/out.png` aren't checked.
    ///
    /// ### Known problems
    ///
    /// Currently, this lint must be allowed at the crate level.
    ///
    /// - This example:
    ///
    /// ```rust
    /// // dylint/dylint/build.rs  (it exists)
    /// ```
    ///
    /// would get flagged here because the workspace root is `supplementary` it did exist, as this
    /// lint doesn't check for project root.
    ///
    /// ### Example
    ///
    /// ```
    /// // See ../nonexistent/path/file.rs for implementation details
    /// fn main() {}
    /// ```
    ///
    /// Use instead:
    ///
    /// ```
    /// // See ../actual/path/file.rs for implementation details
    /// fn main() {}
    /// ```
    pub NONEXISTENT_PATH_IN_COMMENT,
    Warn,
    "file paths in comments that do not exist"
}

#[derive(Default)]
pub struct NonexistentPathInComment {
    /// The roots paths may be relative to, for each directory holding a source file:
    /// the workspace root `cargo metadata` gives, then the repository's root when the
    /// workspace sits inside it (empty when `cargo metadata` fails). Found once per
    /// directory.
    workspace_roots: FxHashMap<PathBuf, Vec<PathBuf>>,
}

impl_lint_pass!(NonexistentPathInComment => [NONEXISTENT_PATH_IN_COMMENT]);

// smoelius: Require at least two '/' to consider a string a path.
const MIN_PATH_SEPARATORS: usize = 2;

static PATH_REGEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[-./\w:]+").unwrap());

impl<'tcx> LateLintPass<'tcx> for NonexistentPathInComment {
    #[allow(clippy::cast_possible_truncation)]
    fn check_crate(&mut self, cx: &LateContext<'tcx>) {
        let source_map = cx.tcx.sess.source_map();

        for file in source_map.files().iter() {
            // Halicarnassus: only Rust sources. Files pulled in with `include_str!` (`.md`,
            // `.json`, `.svg`) are in the source map too, and aren't Rust to tokenize.
            if !is_rust_source(&file.name) {
                continue;
            }
            if let Some(content) = file.src.as_ref() {
                let file_start = file.start_pos;

                // HardMax71: Tokenize so that "//" and "/*" inside string literals are not
                // mistaken for comments.
                let mut end = 0;
                for token in tokenize(content, FrontmatterAllowed::Yes) {
                    let start = end;
                    end += token.len as usize;
                    let (text_start, text_end) = match token.kind {
                        TokenKind::LineComment { doc_style: None | Some(DocStyle::Inner) } => {
                            // smoelius: If the "//" is preceded by ':', assume it is part of a url
                            // (e.g., "https://").
                            if content[..start].ends_with(':') {
                                continue;
                            }
                            (start + 2, end)
                        }
                        TokenKind::BlockComment { terminated, .. } => {
                            (start + 2, if terminated { end - 2 } else { end })
                        }
                        _ => continue,
                    };
                    check_comment(
                        cx,
                        &mut self.workspace_roots,
                        Span::new(
                            file_start + BytePos(text_start as u32),
                            file_start + BytePos(text_end as u32),
                            SyntaxContext::root(),
                            None,
                        ),
                        &content[text_start..text_end],
                        &file.name,
                    );
                }
            }
        }
    }
}

#[allow(clippy::cast_possible_truncation)]
fn check_comment(
    cx: &LateContext<'_>,
    workspace_roots: &mut FxHashMap<PathBuf, Vec<PathBuf>>,
    span: Span,
    comment_text: &str,
    filename: &FileName,
) {
    let base_dir = match filename {
        FileName::Real(real_filename) => {
            real_filename.local_path().expect("failed getting path").parent().unwrap().to_path_buf()
        }
        _ => return,
    };

    for caps in PATH_REGEX.captures_iter(comment_text) {
        let mut path_str = &caps[0];

        if path_str.chars().filter(|&c| c == '/').count() < MIN_PATH_SEPARATORS {
            continue;
        }

        if path_str.starts_with("http://") || path_str.starts_with("https://") {
            continue;
        }

        // smoelius: Strip line and column references.
        let last_slash = path_str.rfind('/').unwrap();
        if let Some(index) = path_str[last_slash..].find(':') {
            path_str = &path_str[..last_slash + index];
        }

        // Halicarnassus: what prose puts around a path, and what isn't a path in this repo.
        // A `NAME=3:/tmp/a.png` or `uds:/tmp/x` prefix goes, and a full stop ending the
        // sentence.
        let mut path_start = caps.get(0).unwrap().start();
        if let Some(colon) = path_str.find(':')
            && path_str.find('/').is_some_and(|slash| colon < slash)
        {
            path_start += colon + 1;
            path_str = &path_str[colon + 1..];
        }
        if let Some(stripped) = path_str.strip_suffix('.')
            && !stripped.ends_with(['.', '/'])
        {
            path_str = stripped;
        }
        if !is_repo_path_like(path_str) {
            continue;
        }

        let full_path = base_dir.join(path_str);

        if full_path.exists() {
            continue;
        }

        let roots = roots(workspace_roots, &base_dir);
        if roots.is_empty() {
            return;
        }

        if roots.iter().any(|root| root.join(path_str).exists()) {
            continue;
        }

        let path_end = path_start + path_str.len();
        let path_span = Span::new(
            span.lo() + BytePos(path_start as u32),
            span.lo() + BytePos(path_end as u32),
            span.ctxt(),
            None,
        );
        span_lint_and_help(
            cx,
            NONEXISTENT_PATH_IN_COMMENT,
            path_span,
            "referenced path does not exist",
            None,
            "verify the path is correct or remove the reference",
        );
    }
}

/// Where a path in a comment beside `base_dir` may be relative to: the workspace root,
/// as upstream, and (Halicarnassus) the repository root above it, the nearest folder
/// with a `.git`, since the plugins workspace nests inside the host's repository and
/// its comments name files from the top.
fn roots<'a>(
    workspace_roots: &'a mut FxHashMap<PathBuf, Vec<PathBuf>>,
    base_dir: &Path,
) -> &'a [PathBuf] {
    workspace_roots.entry(base_dir.to_path_buf()).or_insert_with(|| {
        let Ok(metadata) = MetadataCommand::new().current_dir(base_dir).no_deps().exec() else {
            return Vec::new();
        };
        let workspace_root = metadata.workspace_root.into_std_path_buf();
        let repo_root = workspace_root
            .ancestors()
            .find(|dir| dir.join(".git").exists())
            .filter(|dir| *dir != workspace_root)
            .map(Path::to_path_buf);
        std::iter::once(workspace_root).chain(repo_root).collect()
    })
}

fn is_rust_source(name: &FileName) -> bool {
    match name {
        FileName::Real(real) => {
            real.local_path().is_some_and(|path| path.extension().is_some_and(|ext| ext == "rs"))
        }
        _ => false,
    }
}

/// Whether `path` reads as a file in the repository (Halicarnassus addition). Not an
/// absolute path (`/tmp/out.png`, `<data>/plugin-cache/`, `~/Library/..`: places on the
/// machine, not in the repo), and either relative to the comment (`./`, `../`) or naming
/// a file with an extension, so word lists (`enter/up/down`, `User/Tool/TurnEnd`) and
/// directory names pass.
fn is_repo_path_like(path: &str) -> bool {
    if path.starts_with('/') {
        return false;
    }
    if path.starts_with("./") || path.starts_with("../") {
        return true;
    }
    path.rsplit('/')
        .next()
        .is_some_and(|file| file.rfind('.').is_some_and(|dot| dot > 0 && dot + 1 < file.len()))
}
