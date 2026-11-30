// Ported from Zed (https://github.com/zed-industries/zed),
// tooling/lints/test_fixture/gpui_shared_string/src/lib.rs
// at commit ca2b5741bc838ba14553e7e212aff01742c855a1.
// Copyright 2022 - 2025 Zed Industries, Inc. Licensed under the Apache License, Version 2.0
// (lints/third_party/zed-LICENSE-APACHE).
// Modified for Halicarnassus: none beyond this header.

//! Minimal stand-in for the real `gpui_shared_string` crate. The lint keys
//! off the crate name and the type name `SharedString`, so we only need to
//! reproduce those.

#[derive(Clone)]
pub struct SharedString(String);

impl SharedString {
    pub const fn new_static(s: &'static str) -> Self {
        // The real implementation stores the `'static` pointer; we just wrap
        // an empty String at compile time to keep this `const`.
        let _ = s;
        SharedString(String::new())
    }

    pub fn new(s: impl AsRef<str>) -> Self {
        SharedString(s.as_ref().to_owned())
    }
}

impl From<&str> for SharedString {
    fn from(s: &str) -> Self {
        SharedString(s.to_owned())
    }
}

impl From<String> for SharedString {
    fn from(s: String) -> Self {
        SharedString(s)
    }
}
