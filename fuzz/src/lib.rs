//! What every fuzz target shares: the engine's checks (`matrix_rat_engine::fuzzing`, one
//! function per target, also replayed by the engine's tests) and an allocator with a
//! ceiling.

use std::alloc::{GlobalAlloc, Layout, System};

pub use matrix_rat_engine::fuzzing as targets;

/// The largest single allocation an input may cause. The engine's own ceilings are well
/// under it (a picture's pixels: 256 MiB); one over it is a size taken from the input
/// unchecked. libFuzzer's `-malloc_limit_mb` needs a sanitizer's allocator to see
/// allocations, and these fuzzers are built without one (fuzz/README.md), so the check
/// is here: a refused allocation aborts, and libFuzzer keeps the input as a crash.
const MAX_ALLOCATION: usize = 512 * 1024 * 1024;

struct Capped;

// SAFETY: every call is passed on to the system allocator unchanged, or refused with a
// null pointer, which callers of `GlobalAlloc` must expect.
unsafe impl GlobalAlloc for Capped {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() > MAX_ALLOCATION {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller's layout, as it came.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if layout.size() > MAX_ALLOCATION {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller's layout, as it came.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `System` with this layout (above).
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > MAX_ALLOCATION {
            return std::ptr::null_mut();
        }
        // SAFETY: `ptr` came from `System` with this layout (above).
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Capped = Capped;
