//! Per-thread allocation accounting for the Python engine's memory cap.
//!
//! RustPython has no heap limit of its own, so the process allocator is wrapped
//! to count the bytes each thread holds. While a Python script runs, its thread
//! has a limit; going over it raises a flag that the watcher thread turns into a
//! `MemoryError` inside the script. Outside Python threads the cost is one
//! thread-local add per allocation.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct CountingAlloc;

thread_local! {
    static USED: Cell<isize> = const { Cell::new(0) };
    static LIMIT: Cell<isize> = const { Cell::new(0) };
    static FLAG: Cell<*const AtomicBool> = const { Cell::new(std::ptr::null()) };
}

#[inline]
fn track(delta: isize) {
    let _ = USED.try_with(|u| {
        let now = u.get() + delta;
        u.set(now);
        if delta > 0 {
            let _ = LIMIT.try_with(|l| {
                let limit = l.get();
                if limit != 0 && now > limit {
                    let _ = FLAG.try_with(|f| {
                        let p = f.get();
                        if !p.is_null() {
                            // SAFETY: `Guard` keeps the flag alive while the pointer is set.
                            unsafe { (*p).store(true, Ordering::Relaxed) };
                        }
                    });
                }
            });
        }
    });
}

// SAFETY: delegates to the system allocator; only adds bookkeeping.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            track(l.size() as isize);
        }
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(l) };
        if !p.is_null() {
            track(l.size() as isize);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        track(-(l.size() as isize));
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, l, new) };
        if !q.is_null() {
            track(new as isize - l.size() as isize);
        }
        q
    }
}

/// Limits this thread's heap growth (from now) to `bytes`; clears on drop.
pub struct Guard {
    _flag: std::sync::Arc<AtomicBool>,
}

impl Guard {
    pub fn new(bytes: usize, flag: std::sync::Arc<AtomicBool>) -> Self {
        let used = USED.with(Cell::get);
        LIMIT.with(|l| l.set(used.saturating_add(bytes as isize).max(1)));
        FLAG.with(|f| f.set(std::sync::Arc::as_ptr(&flag)));
        Self { _flag: flag }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = LIMIT.try_with(|l| l.set(0));
        let _ = FLAG.try_with(|f| f.set(std::ptr::null()));
    }
}
