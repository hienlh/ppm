//! Test builds only: a global allocator that counts the bytes one thread allocates while a
//! measured piece of code runs. A memory bound checked against the process's RSS cannot tell one
//! test from another, because `cargo test` runs tests on parallel threads of one process: whatever
//! the other tests allocate in the same window lands in the same figure. Counting on the measuring
//! thread sees only what the code under test asks for itself.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

struct ThreadCounting;

thread_local! {
    // `const` and `Copy`: no lazy initialisation and no destructor, so reading them can never
    // allocate (which would re-enter the allocator).
    static MEASURING: Cell<bool> = const { Cell::new(false) };
    static ALLOCATED: Cell<usize> = const { Cell::new(0) };
}

fn note_allocated(bytes: usize) {
    // `try_with`: a thread being torn down may already have lost its locals.
    let _ = MEASURING.try_with(|on| {
        if on.get() {
            let _ = ALLOCATED.try_with(|total| total.set(total.get().saturating_add(bytes)));
        }
    });
}

unsafe impl GlobalAlloc for ThreadCounting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            note_allocated(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            note_allocated(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let moved = unsafe { System.realloc(ptr, layout, new_size) };
        if !moved.is_null() {
            note_allocated(new_size.saturating_sub(layout.size()));
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: ThreadCounting = ThreadCounting;

/// Runs `f` on this thread and answers its result with every byte it allocated: each successful
/// allocation's size plus each reallocation's growth, with frees ignored. That is a budget at
/// least as strict as the peak `f` holds, and nothing freed inside `f` (whenever it was
/// allocated) can lower it. Work `f` hands to other threads is not counted.
pub(crate) fn allocated_bytes<R>(f: impl FnOnce() -> R) -> (R, usize) {
    ALLOCATED.with(|total| total.set(0));
    MEASURING.with(|on| on.set(true));
    let out = f();
    MEASURING.with(|on| on.set(false));
    (out, ALLOCATED.with(Cell::get))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hint::black_box;

    #[test]
    fn counts_every_allocation_and_ignores_frees() {
        let ((), total) = allocated_bytes(|| {
            let a = black_box(vec![1u8; 4 << 20]);
            drop(a);
            let b = black_box(vec![2u8; 2 << 20]);
            drop(b);
        });
        assert!((6 << 20..(6 << 20) + 64 * 1024).contains(&total), "total {total}");
    }

    #[test]
    fn a_free_of_memory_allocated_before_the_window_does_not_hide_an_allocation() {
        let earlier = black_box(vec![0u8; 64 << 20]);
        let ((), total) = allocated_bytes(move || {
            drop(earlier);
            drop(black_box(vec![9u8; 48 << 20]));
        });
        assert!(total >= 48 << 20, "total {total}");
    }

    #[test]
    fn reallocation_growth_counts() {
        let mut v: Vec<u8> = Vec::with_capacity(1 << 20);
        let ((), total) = allocated_bytes(|| v.reserve_exact(5 << 20));
        assert!(total >= 4 << 20, "total {total}");
        black_box(v);
    }

    #[test]
    fn other_threads_do_not_count() {
        let ((), total) = allocated_bytes(|| {
            std::thread::scope(|s| {
                s.spawn(|| drop(black_box(vec![0u8; 64 << 20])));
            });
        });
        // The spawn itself allocates a little on this thread; the 64 MiB is the other thread's.
        assert!(total < 1 << 20, "total {total}");
    }
}
