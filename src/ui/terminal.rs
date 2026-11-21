//! The native terminal element behind the `terminal` node kind: VT emulation,
//! grid rendering, keyboard/paste input and PTY resizing for a plugin-owned
//! process (see src/processes).
//!
//! CONTRACT STUB: the signature of `element` is fixed (src/plugins/view.rs
//! calls it); the body is to be implemented.

use gpui::{AnyElement, App, IntoElement, ParentElement, Styled, Window, div};

use crate::plugins::runtime::t;

pub fn element(plugin: &str, spec: &t::TerminalSpec, window: &mut Window, cx: &mut App) -> AnyElement {
    let _ = (plugin, window, cx);
    div()
        .size_full()
        .child(format!("terminal {} (not implemented yet)", spec.process))
        .into_any_element()
}
