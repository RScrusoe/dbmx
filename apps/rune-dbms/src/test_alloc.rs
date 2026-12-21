//! Test-only counting allocator.
//!
//! Counts heap allocations made on the calling thread while [`count`] runs, so
//! per-frame or per-keystroke allocation budgets can be asserted without
//! timing noise. The counter is thread-local: parallel tests never see each
//! other's allocations.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct Counting;

thread_local! {
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
}

fn note() {
    ENABLED.with(|enabled| {
        if enabled.get() {
            ALLOCS.with(|allocs| allocs.set(allocs.get() + 1));
        }
    });
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Run `f` and return its result plus the number of allocations it made on
/// this thread (including reallocations; deallocations are not counted).
pub fn count<T>(f: impl FnOnce() -> T) -> (T, usize) {
    ALLOCS.with(|allocs| allocs.set(0));
    ENABLED.with(|enabled| enabled.set(true));
    let result = f();
    ENABLED.with(|enabled| enabled.set(false));
    (result, ALLOCS.with(Cell::get))
}
