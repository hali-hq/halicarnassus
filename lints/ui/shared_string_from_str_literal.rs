// Tests for the `shared_string_from_str_literal` lint.
// Adapted from Zed's tooling/lints test_fixture/consumer (Apache-2.0; README.md, Credits).

#![allow(unused)]

extern crate gpui;

use gpui::SharedString;

// Should fire: `from` with a short literal (≤ 23 bytes).
pub fn from_short() -> SharedString {
    SharedString::from("Favorites")
}

// Should fire at elevated severity: `from` with a long literal (> 23 bytes).
pub fn from_long() -> SharedString {
    SharedString::from("Right-click for more options")
}

// Should fire: explicit `.into()` from a string literal.
pub fn into_short() -> SharedString {
    "hello".into()
}

// Should fire: `SharedString::new("...")`.
pub fn new_short() -> SharedString {
    SharedString::new("hi")
}

// Should fire: `.into()` on a string literal that exceeds the 23-byte cap.
pub fn into_long() -> SharedString {
    "this literal is definitely longer than twenty three bytes".into()
}

// Should fire, keeping the raw string: `from` with a raw literal.
pub fn from_raw() -> SharedString {
    SharedString::from(r#"say "hi""#)
}

// Should NOT fire: the zero-cost constructor.
pub fn new_static_short() -> SharedString {
    SharedString::new_static("Favorites")
}

// Should NOT fire: non-literal input.
pub fn from_variable(s: &str) -> SharedString {
    SharedString::from(s)
}

// Should NOT fire: `.into()` on a non-literal.
pub fn into_variable(s: &str) -> SharedString {
    s.into()
}

// Should NOT fire: the literal is converted inside a generic function, not here.
fn takes_into(_s: impl Into<SharedString>) {}

pub fn generic_argument() {
    takes_into("label");
}

fn main() {}
