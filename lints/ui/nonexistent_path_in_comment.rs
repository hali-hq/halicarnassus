// Tests for the `nonexistent_path_in_comment` lint. Adapted from Trail of Bits' Dylint,
// the nonexistent_path_in_comment example's UI test (Apache-2.0 OR MIT; README.md,
// Credits). The paths that exist are this file's own, and ones in this library.

// This path does not exist
// See ../nonexistent/path/file.rs

// This path should exist
// See ../src/lib.rs

/* This is a block comment with a nonexistent path
   See ../another/nonexistent/path/file.go
*/

// Single dot path that does exist
// ./nonexistent_path_in_comment.rs

// Single dot path that does not exist
// The span ./ido/not/exist.rs only points to the path

// Workspace root path that does exist
// ui/nonexistent_path_in_comment.rs

// Negative test: urls
// This is a url: https://github.com/trailofbits/dylint

// Nonexistent path with line and column reference
// See ../nonexistent/path/file.rs:1:1

// Don't strip back to a colon before the last slash
// See ../nonexistent:directory:with:colons/file.rs:1:1

// Negative test: existing path with line and column reference
// See ../src/lib.rs:1:1

// Halicarnassus: negative tests, things that aren't paths in this repo
// Keys: enter/up/down, roles User/Tool/TurnEnd, ANSI 4/10/11 and Codex/gpt-5.4/xhigh.
// Machine paths: /tmp/out.png, <data>/plugin-cache/ and ~/Library/Application Support
// Prefixed machine paths: HAL_SCREENSHOT=3:/tmp/a.png and uds:/tmp/cc-socks/x
// A directory name without ./ or ../: .git/info/exclude

// Halicarnassus: still flagged, a missing file with an extension, ending a sentence
// See missing/folder/file.rs.

// Halicarnassus: still flagged, and only the part after the prefix: FILE=3:missing/dir/b.rs

// Halicarnassus: an existing file ending a sentence is found: ../src/lib.rs.

// Halicarnassus: a file named from the repository's root, above this workspace, is found:
// plugins/sdk/src/lib.rs

// Negative test: comment markers inside string literals
const STRING: &str = "// See ../nonexistent/path/file.rs";
const BYTE_STRING: &[u8] = b"// See ../nonexistent/path/file.rs";
const RAW_STRING: &str = r"/* See ../nonexistent/path/file.rs */";
const JSON: &str = include_str!("nonexistent_path_in_comment.json");
// Halicarnassus: a file that isn't Rust isn't read, even with `//` outside a string.
const MARKDOWN: &str = include_str!("nonexistent_path_in_comment.md");

fn main() {
    let _ = (STRING, BYTE_STRING, RAW_STRING, JSON, MARKDOWN);
}
