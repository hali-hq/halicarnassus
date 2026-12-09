//! The few runtime helpers the generated bindings call, vendored from
//! `wit-bindgen` 0.64's `rt` module (Apache-2.0 WITH LLVM-exception OR
//! Apache-2.0 OR MIT). Depending on the `wit-bindgen` crate itself would pull in
//! a build script, and build scripts must be compiled and linked for the Mac —
//! which needs Xcode. On `wasm32-wasip2` the standard library already exports
//! `cabi_realloc`, so nothing else is needed.
//!
//! The SAFETY arguments below hold against how 0.64's generated code uses
//! these. When `gen/` bumps `wit-bindgen`, compare this file with that
//! version's `rt` module and its callers again.

extern crate alloc;

use alloc::alloc::Layout;
use core::ptr::{self, NonNull};

/// Called by the generated bindings; only needed on wasip1 (unsupported here).
pub fn maybe_link_cabi_realloc() {}

/// Declares the host imports the generated bindings call. In wasm it's a plain
/// import block. Elsewhere (a plugin's native `cargo test`) there's no host, so
/// each import is a stub that panics, as 0.63's generated code had. (0.64's own
/// version looks native imports up in a resolver registry instead; nothing here
/// needs that.)
#[doc(hidden)]
#[macro_export]
macro_rules! __extern_wasm {
    (
        #[link(wasm_import_module = $module:literal)]
        unsafe extern "C" {
            $(
                #[link_name = $name:literal]
                $vis:vis fn $func_name:ident ( $($arg:ident : $ty:ty),* $(,)? ) $(-> $ret:ty)?;
            )*
        }
    ) => {
        $(
            #[cfg(not(target_family = "wasm"))]
            #[allow(dead_code, unused_variables, reason = "mirrors the wasm imports; a test may use none")]
            $vis unsafe fn $func_name($($arg: $ty),*) $(-> $ret)? {
                unreachable!(concat!("host import `", $module, "#", $name, "` called outside wasm"))
            }
        )*

        #[cfg(target_family = "wasm")]
        #[link(wasm_import_module = $module)]
        unsafe extern "C" {
            $(
                #[link_name = $name]
                $vis fn $func_name($($arg: $ty),*) $(-> $ret)?;
            )*
        }
    };
}

#[doc(hidden)]
pub use crate::__extern_wasm as extern_wasm;

/// Frees canonical-ABI scratch memory when dropped.
pub struct Cleanup {
    ptr: NonNull<u8>,
    layout: Layout,
}

// SAFETY: `Cleanup` uniquely owns its allocation (nothing else frees it), and
// the global allocator may free from any thread, so moving or sharing the
// handle is fine. (Wasm components are single-threaded anyway; the bindings
// only need these so it can sit in statics and futures.)
unsafe impl Send for Cleanup {}
// SAFETY: `&Cleanup` gives no access to the memory at all; see `Send`.
unsafe impl Sync for Cleanup {}

impl Cleanup {
    pub fn new(layout: Layout) -> (*mut u8, Option<Cleanup>) {
        if layout.size() == 0 {
            return (ptr::null_mut(), None);
        }
        // SAFETY: `layout` has a non-zero size (checked above), as `alloc`
        // requires; a null result is handled below.
        let ptr = unsafe { alloc::alloc::alloc(layout) };
        let Some(ptr) = NonNull::new(ptr) else { alloc::alloc::handle_alloc_error(layout) };
        (ptr.as_ptr(), Some(Cleanup { ptr, layout }))
    }

    #[expect(
        clippy::mem_forget,
        reason = "the allocation passed to the host (canonical ABI): it must not be freed here"
    )]
    pub fn forget(self) {
        core::mem::forget(self);
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        // SAFETY: `ptr` came from `alloc` with this same `layout` in `new`,
        // and this is the only place it's freed: `forget` skips the drop
        // when ownership passed elsewhere (to the host, via the canonical ABI).
        unsafe { alloc::alloc::dealloc(self.ptr.as_ptr(), self.layout) }
    }
}
