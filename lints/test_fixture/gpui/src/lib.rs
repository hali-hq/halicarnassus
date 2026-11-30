// Ported from Zed (https://github.com/zed-industries/zed),
// tooling/lints/test_fixture/gpui/src/lib.rs
// at commit ca2b5741bc838ba14553e7e212aff01742c855a1.
// Copyright 2022 - 2025 Zed Industries, Inc. Licensed under the Apache License, Version 2.0
// (lints/third_party/zed-LICENSE-APACHE).
// Modified for Halicarnassus: re-exports `SharedString` from the
// `gpui_shared_string` stand-in, as the real gpui does.

//! Minimal stand-in for the real `gpui` crate. The lints key off the crate
//! name and the type names, so we only need to reproduce the relevant API
//! surface.

use std::marker::PhantomData;

// The real gpui re-exports it the same way, so the lints see `gpui_shared_string`.
pub use gpui_shared_string::SharedString;

// --- AppContext ---

pub trait AppContext {
    fn as_app_mut(&mut self) -> &mut App;
}

// --- App ---

pub struct App;

impl AppContext for App {
    fn as_app_mut(&mut self) -> &mut App {
        self
    }
}

// --- Context ---

pub struct Context<'a, T> {
    _marker: PhantomData<&'a mut T>,
}

impl<T> AppContext for Context<'_, T> {
    fn as_app_mut(&mut self) -> &mut App {
        unimplemented!()
    }
}

impl<T> Context<'_, T> {
    pub fn notify(&mut self) {}
}

// --- Window ---

pub struct Window;

// --- Entity ---

pub struct Entity<T> {
    _marker: PhantomData<T>,
}

impl<T> Entity<T> {
    pub fn update<R, C: AppContext>(
        &self,
        _cx: &mut C,
        _f: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> R {
        unimplemented!()
    }

    pub fn read<'a>(&self, _cx: &'a App) -> &'a T {
        unimplemented!()
    }

    pub fn read_with<R>(&self, _cx: &App, _f: impl FnOnce(&T, &App) -> R) -> R {
        unimplemented!()
    }

    pub fn downgrade(&self) -> WeakEntity<T> {
        unimplemented!()
    }
}

// --- WeakEntity ---

pub struct WeakEntity<T> {
    _marker: PhantomData<T>,
}

impl<T> WeakEntity<T> {
    pub fn update<R, C: AppContext>(
        &self,
        _cx: &mut C,
        _f: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> Result<R, ()> {
        unimplemented!()
    }
}

// --- Render traits ---

pub trait IntoElement {}

pub trait Render: 'static + Sized {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement;
}

pub trait RenderOnce: 'static {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement;
}

impl IntoElement for () {}
impl IntoElement for &str {}
