use optimal_core::perf;
use std::alloc::{GlobalAlloc, Layout, System};

struct Counting;
#[global_allocator]
static ALLOCATOR: Counting = Counting;

// The counters only use atomics and cannot themselves allocate.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        count(ptr, layout.size());
        ptr
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        count(ptr, layout.size());
        ptr
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let new = unsafe { System.realloc(ptr, layout, size) };
        count(new, size);
        new
    }
}
fn count(ptr: *mut u8, size: usize) {
    if perf::enabled() && !ptr.is_null() {
        perf::ALLOCATIONS.add(1);
        perf::ALLOCATED_BYTES.add(size as u64);
    }
}
