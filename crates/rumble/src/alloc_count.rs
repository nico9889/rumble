//! Test-only counting allocator: counts the Rust heap allocations a closure makes on the current
//! thread (STEP 9.6, a copy of librumble's `tests/alloc_free_voice.rs` harness, WP-L04 plan §5.2).
//!
//! rumble is a binary crate, so the harness cannot live in its own integration-test binary as in
//! librumble: it is the global allocator of the whole unit-test binary. It only counts while armed,
//! per thread, so the other tests (which libtest runs on other threads) are not affected. A measured
//! closure must not print: printing allocates.
//!
//! What it cannot see: libopus allocates (if at all) through C `malloc`, which a Rust global
//! allocator never sees. The count covers the Rust heap.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct Counting;

thread_local! {
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static COUNT: Cell<u64> = const { Cell::new(0) };
}

fn note_allocation() {
    // `try_with`: during thread teardown the slots may be gone; nothing is measured then.
    if ARMED.try_with(Cell::get).unwrap_or(false) {
        let _ = COUNT.try_with(|count| count.set(count.get() + 1));
    }
}

// SAFETY: every method delegates to `System` unchanged; the bookkeeping touches only `const`
// thread-locals of `Cell`s, which neither allocate nor have destructors.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note_allocation();
        // SAFETY: forwarded with the caller's guarantees.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note_allocation();
        // SAFETY: forwarded with the caller's guarantees.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note_allocation();
        // SAFETY: forwarded with the caller's guarantees.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded with the caller's guarantees.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Runs `f` with the counter armed and returns the number of allocations it made on this thread,
/// with its result.
pub fn count<R>(f: impl FnOnce() -> R) -> (u64, R) {
    COUNT.with(|c| c.set(0));
    ARMED.with(|a| a.set(true));
    let result = f();
    ARMED.with(|a| a.set(false));
    (COUNT.with(Cell::get), result)
}

#[cfg(test)]
mod tests {
    use super::count;

    #[test]
    fn counts_only_what_the_closure_allocates() {
        let (n, v) = count(|| vec![1u8; 16]);
        assert_eq!(n, 1);
        let (n, ()) = count(|| drop(v));
        assert_eq!(n, 0);
        let (n, _) = count(|| 2 + 2);
        assert_eq!(n, 0);
    }
}
