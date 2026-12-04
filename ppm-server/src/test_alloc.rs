//! Test builds only: a global allocator that counts the bytes one thread holds while a measured
//! piece of code runs. A memory bound checked against the process's RSS cannot tell one test from
//! another, because `cargo test` runs tests on parallel threads of one process: whatever the other
//! tests allocate in the same window lands in the same figure. Counting on the measuring thread
//! sees only what the code under test allocates (and frees) itself.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

struct ThreadCounting;

thread_local! {
    // `const` and `Copy`: no lazy initialisation and no destructor, so reading them can never
    // allocate (which would re-enter the allocator).
    static MEASURING: Cell<bool> = const { Cell::new(false) };
    static LIVE: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
}

fn note(delta: isize) {
    // `try_with`: a thread being torn down may already have lost its locals.
    let _ = MEASURING.try_with(|on| {
        if on.get() {
            let _ = LIVE.try_with(|live| {
                let now = live.get() + delta;
                live.set(now);
                let _ = PEAK.try_with(|peak| peak.set(peak.get().max(now)));
            });
        }
    });
}

unsafe impl GlobalAlloc for ThreadCounting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            note(layout.size() as isize);
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            note(layout.size() as isize);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        note(-(layout.size() as isize));
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let grown = unsafe { System.realloc(ptr, layout, new_size) };
        if !grown.is_null() {
            note(new_size as isize - layout.size() as isize);
        }
        grown
    }
}

#[global_allocator]
static ALLOCATOR: ThreadCounting = ThreadCounting;

/// Runs `f` on this thread and answers its result with the most bytes it held at once, counted
/// from where it began (memory it freed that was allocated before does not lower the start).
/// Work `f` hands to other threads is not counted.
pub(crate) fn peak_heap_bytes<R>(f: impl FnOnce() -> R) -> (R, usize) {
    LIVE.with(|live| live.set(0));
    PEAK.with(|peak| peak.set(0));
    MEASURING.with(|on| on.set(true));
    let out = f();
    MEASURING.with(|on| on.set(false));
    (out, PEAK.with(Cell::get).max(0) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_what_the_closure_holds_at_its_peak() {
        let ((), peak) = peak_heap_bytes(|| {
            let a = vec![1u8; 4 << 20];
            let b = vec![2u8; 2 << 20];
            drop(a);
            drop(b);
            let c = vec![3u8; 1 << 20];
            drop(c);
        });
        assert!((6 << 20..(6 << 20) + 64 * 1024).contains(&peak), "peak {peak}");
    }

    #[test]
    fn other_threads_do_not_count() {
        let ((), peak) = peak_heap_bytes(|| {
            std::thread::scope(|s| {
                s.spawn(|| drop(std::hint::black_box(vec![0u8; 64 << 20])));
            });
        });
        // The spawn itself allocates a little on this thread; the 64 MiB is the other thread's.
        assert!(peak < 1 << 20, "peak {peak}");
    }
}
