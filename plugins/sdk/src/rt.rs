//! The few runtime helpers the generated bindings call, vendored from
//! `wit-bindgen` 0.63's `rt` module (Apache-2.0 WITH LLVM-exception OR
//! Apache-2.0 OR MIT). Depending on the `wit-bindgen` crate itself would pull in
//! a build script, and build scripts must be compiled and linked for the Mac —
//! which needs Xcode. On `wasm32-wasip2` the standard library already exports
//! `cabi_realloc`, so nothing else is needed.

extern crate alloc;

use alloc::alloc::Layout;
use core::ptr::{self, NonNull};

/// Called by the generated bindings; only needed on wasip1 (unsupported here).
pub fn maybe_link_cabi_realloc() {}

/// Run static constructors once, at the start of the first export call.
#[cfg(target_arch = "wasm32")]
pub fn run_ctors_once() {
    static mut RUN: bool = false;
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

unsafe impl Send for Cleanup {}
unsafe impl Sync for Cleanup {}

impl Cleanup {
    pub fn new(layout: Layout) -> (*mut u8, Option<Cleanup>) {
        if layout.size() == 0 {
            return (ptr::null_mut(), None);
        }
        let ptr = unsafe { alloc::alloc::alloc(layout) };
        let ptr = match NonNull::new(ptr) {
            Some(ptr) => ptr,
            None => alloc::alloc::handle_alloc_error(layout),
        };
        (ptr.as_ptr(), Some(Cleanup { ptr, layout }))
    }

    pub fn forget(self) {
        core::mem::forget(self);
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        unsafe { alloc::alloc::dealloc(self.ptr.as_ptr(), self.layout) }
    }
}
