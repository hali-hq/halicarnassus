// Tests for the `notify_in_render` lint.
// Adapted from Zed's tooling/lints test_fixture/render_consumer (Apache-2.0; README.md,
// Credits).

#![allow(unused)]

extern crate gpui;

use gpui::*;

// ============================================================
// SHOULD WARN
// ============================================================

struct NotifyView {
    count: u32,
}

impl Render for NotifyView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.count += 1;
        cx.notify();
        ()
    }
}

// ============================================================
// SHOULD NOT WARN
// ============================================================

// notify outside render
fn notify_outside_render<T>(cx: &mut Context<'_, T>) {
    cx.notify();
}

// notify inside a closure in render (event handler — runs later)
struct NotifyClosureView;

impl Render for NotifyClosureView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _handler = |cx: &mut Context<'_, Self>| {
            cx.notify();
        };
        ()
    }
}

// a `render` that doesn't implement gpui's `Render`
struct NotAView;

impl NotAView {
    fn render(&mut self, cx: &mut Context<'_, Self>) {
        cx.notify();
    }
}

fn main() {}
