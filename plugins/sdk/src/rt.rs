//! The few runtime helpers the generated bindings call, vendored from
//! `wit-bindgen` 0.63's `rt` module (Apache-2.0 WITH LLVM-exception OR
//! Apache-2.0 OR MIT). Depending on the `wit-bindgen` crate itself would pull in
//! a build script, and build scripts must be compiled and linked for the Mac —
//! which needs Xcode. On `wasm32-wasip2` the standard library already exports
//! `cabi_realloc`, so nothing else is needed.
//!
//! The SAFETY arguments below hold against how 0.63's generated code uses
//! these. When `gen/` bumps `wit-bindgen`, compare this file with that
//! version's `rt` module and its callers again.

extern crate alloc;

use alloc::alloc::Layout;
use core::ptr::{self, NonNull};

/// Called by the generated bindings; only needed on wasip1 (unsupported here).
pub fn maybe_link_cabi_realloc() {}

/// Run static constructors once, at the start of the first export call.
#[cfg(target_arch = "wasm32")]
pub fn run_ctors_once() {
    static mut RUN: bool = false;
    // SAFETY: a component instance runs on one thread and the host never
    // re-enters an export while another is running, so nothing reads or
    // writes `RUN` concurrently. `__wasm_call_ctors` is the linker's
    // constructor entry point, which takes no arguments and is safe to call
    // once; the flag keeps it to once.
    unsafe {
        if !RUN {
            unsafe extern "C" {
                fn __wasm_call_ctors();
            }
            __wasm_call_ctors();
            RUN = true;
        }
    }
}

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
        let ptr = match NonNull::new(ptr) {
            Some(ptr) => ptr,
            None => alloc::alloc::handle_alloc_error(layout),
        };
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
