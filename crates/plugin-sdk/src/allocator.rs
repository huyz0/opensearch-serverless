//! A global allocator that serves a plugin's memory from the host's `alloc`
//! and `free`, so the host counts what the library holds.
//!
//! A plugin opts in with
//! `#[global_allocator] static A: oss_plugin_sdk::HostAllocator = oss_plugin_sdk::HostAllocator::new();`
//! and the manifest key `plugin.allocator: host`. Until the host's table is
//! installed (at `oss_plugin_init`) the system allocator serves; a block made
//! then and freed later goes back through the host's `free`, which is the same
//! system allocator, so the memory is valid and the host's count only errs
//! low. A refused `alloc` answers null, which Rust turns into an abort of the
//! process: the limit is a ceiling, not a back-pressure signal.

use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering};

use oss_ext::c_abi::{HostAllocFn, HostFreeFn};

/// The host's allocator entries and the context they take.
struct Table {
    ctx: usize,
    alloc: HostAllocFn,
    free: HostFreeFn,
}

static TABLE: AtomicPtr<Table> = AtomicPtr::new(std::ptr::null_mut());

/// Installs the host's allocator entries; the first table wins, because the
/// host's context lives for the life of the process.
pub fn install(ctx: *mut c_void, alloc: HostAllocFn, free: HostFreeFn) {
    let table = Box::into_raw(Box::new(Table {
        ctx: ctx as usize,
        alloc,
        free,
    }));
    if TABLE
        .compare_exchange(
            std::ptr::null_mut(),
            table,
            Ordering::SeqCst,
            Ordering::SeqCst,
        )
        .is_err()
    {
        // SAFETY: `table` was made by `Box::into_raw` above and never shared.
        #[allow(unsafe_code)]
        drop(unsafe { Box::from_raw(table) });
    }
}

fn table() -> Option<&'static Table> {
    // SAFETY: a stored pointer is a leaked `Box<Table>`, never freed.
    #[allow(unsafe_code)]
    unsafe {
        TABLE.load(Ordering::SeqCst).as_ref()
    }
}

/// The global allocator that counts through the host. See the module docs.
#[derive(Debug, Default)]
pub struct HostAllocator;

impl HostAllocator {
    /// The allocator, for a `#[global_allocator]` static.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

// SAFETY: every method either forwards to the system allocator or to the
// host's `alloc`/`free`, which the ABI requires to honour `Layout` the way
// `std::alloc` does (non-null aligned block of `size`, freed with the same
// size and alignment).
#[allow(unsafe_code)]
unsafe impl GlobalAlloc for HostAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        match table() {
            Some(t) if layout.size() != 0 => {
                (t.alloc)(t.ctx as *mut c_void, layout.size(), layout.align())
            }
            // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract.
            _ => unsafe { System.alloc(layout) },
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        match table() {
            Some(t) if layout.size() != 0 => {
                (t.free)(t.ctx as *mut c_void, ptr, layout.size(), layout.align());
            }
            // SAFETY: the caller upholds `GlobalAlloc::dealloc`'s contract.
            _ => unsafe { System.dealloc(ptr, layout) },
        }
    }
}
