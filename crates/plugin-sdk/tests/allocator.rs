//! The host allocator: blocks go through the host's `alloc` and `free` once
//! a table is installed, and through the system before that.

#![allow(
    unsafe_code,
    clippy::undocumented_unsafe_blocks,
    reason = "the test calls a GlobalAlloc by hand with layouts it made itself"
)]

use std::alloc::{GlobalAlloc, Layout};
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

use oss_plugin_sdk::HostAllocator;
use oss_plugin_sdk::private::install_allocator;

static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static FREES: AtomicUsize = AtomicUsize::new(0);
static LIMIT: AtomicUsize = AtomicUsize::new(usize::MAX);

extern "C" fn alloc(_ctx: *mut c_void, size: usize, align: usize) -> *mut u8 {
    if size > LIMIT.load(Ordering::SeqCst) {
        return std::ptr::null_mut();
    }
    ALLOCS.fetch_add(size, Ordering::SeqCst);
    let layout = Layout::from_size_align(size, align).unwrap();
    #[allow(unsafe_code)]
    unsafe {
        std::alloc::alloc(layout)
    }
}

extern "C" fn free(_ctx: *mut c_void, ptr: *mut u8, size: usize, align: usize) {
    FREES.fetch_add(size, Ordering::SeqCst);
    let layout = Layout::from_size_align(size, align).unwrap();
    #[allow(unsafe_code)]
    unsafe {
        std::alloc::dealloc(ptr, layout);
    }
}

#[test]
#[allow(unsafe_code)]
fn blocks_go_through_the_host_once_installed_and_a_refusal_is_null() {
    let a = HostAllocator::new();
    let layout = Layout::from_size_align(64, 8).unwrap();

    // Before a table is installed the system serves, and the host sees nothing.
    let early = unsafe { a.alloc(layout) };
    assert!(!early.is_null());
    assert_eq!(ALLOCS.load(Ordering::SeqCst), 0);

    install_allocator(std::ptr::null_mut(), alloc, free);

    let p = unsafe { a.alloc(layout) };
    assert!(!p.is_null());
    assert_eq!(ALLOCS.load(Ordering::SeqCst), 64);
    unsafe { a.dealloc(p, layout) };
    assert_eq!(FREES.load(Ordering::SeqCst), 64);

    let z = unsafe { a.alloc_zeroed(layout) };
    assert!(
        unsafe { std::slice::from_raw_parts(z, 64) }
            .iter()
            .all(|b| *b == 0)
    );
    unsafe { a.dealloc(z, layout) };

    let grown = unsafe { a.realloc(early, layout, 128) };
    assert!(!grown.is_null());
    unsafe { a.dealloc(grown, Layout::from_size_align(128, 8).unwrap()) };

    // A second table is ignored: the first one's context lives for the process.
    extern "C" fn other(_: *mut c_void, _: usize, _: usize) -> *mut u8 {
        std::ptr::null_mut()
    }
    install_allocator(std::ptr::null_mut(), other, free);
    let again = unsafe { a.alloc(layout) };
    assert!(!again.is_null());
    unsafe { a.dealloc(again, layout) };

    LIMIT.store(32, Ordering::SeqCst);
    assert!(unsafe { a.alloc(layout) }.is_null());
}
