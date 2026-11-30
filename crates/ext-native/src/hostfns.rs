//! The functions of the host table a library calls. Each takes pointers a
//! library chose, so each checks every length against a ceiling and every
//! pointer for null before it reads or writes, and none unwinds into the
//! library.

use std::alloc::Layout;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::slice;
use std::sync::atomic::{AtomicU64, Ordering};

use oss_ext::c_abi::{OssBuf, OssSlice};
use oss_ext::host::HostError;

use crate::bridge;

/// Longest operation name a library may pass.
pub const MAX_OP_BYTES: usize = 32;
/// Most bytes a library may send to, or take from, one operation.
pub const MAX_HOST_BYTES: usize = 4 * 1024 * 1024;
/// Largest alignment `alloc` grants.
pub const MAX_ALIGN: usize = 4096;

/// What `alloc` and `free` count for one library.
#[derive(Debug)]
pub struct HostState {
    held: AtomicU64,
    limit: u64,
}

impl HostState {
    /// A library that may hold `limit` bytes through the host's allocator.
    pub fn new(limit: u64) -> Self {
        Self {
            held: AtomicU64::new(0),
            limit,
        }
    }

    /// Bytes the library holds now.
    pub fn held(&self) -> u64 {
        self.held.load(Ordering::SeqCst)
    }

    fn take(&self, size: u64) -> bool {
        let mut cur = self.held.load(Ordering::SeqCst);
        loop {
            let next = cur.saturating_add(size);
            if next > self.limit {
                return false;
            }
            match self
                .held
                .compare_exchange(cur, next, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return true,
                Err(now) => cur = now,
            }
        }
    }

    fn give(&self, size: u64) {
        let _ = self
            .held
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |h| {
                Some(h.saturating_sub(size))
            });
    }
}

/// A copy of the bytes of a slice a library lent for this call, when its
/// length is within `max` and a non-empty one has a pointer.
fn lent(slice: OssSlice, max: usize) -> Option<Vec<u8>> {
    if slice.len > max {
        return None;
    }
    if slice.len == 0 {
        return Some(Vec::new());
    }
    if slice.ptr.is_null() {
        return None;
    }
    // SAFETY: the pointer is not null and the library promised `len` readable
    // bytes for the length of this call; `len` is at most `max`. The bytes
    // are copied here and the borrow ends in this expression.
    #[allow(unsafe_code)]
    Some(unsafe { slice::from_raw_parts(slice.ptr, slice.len) }.to_vec()) // ALLOC: at most `max`.
}

fn run(op: OssSlice, input: OssSlice, out: *mut OssBuf) -> i32 {
    let (Some(op), Some(input)) = (lent(op, MAX_OP_BYTES), lent(input, MAX_HOST_BYTES)) else {
        return HostError::Invalid.code();
    };
    if out.is_null() {
        return HostError::Invalid.code();
    }
    // SAFETY: `out` is not null and the library gave one `OssBuf` for this
    // call; it is `Copy` and is read once.
    #[allow(unsafe_code)]
    let buf = unsafe { *out };
    let Ok(op) = String::from_utf8(op) else {
        return HostError::Invalid.code();
    };
    let cap = buf.cap.min(MAX_HOST_BYTES);
    match bridge::ask(op, input, cap) {
        Err(e) => e.code(),
        Ok(answer) if answer.len() > cap || buf.ptr.is_null() && !answer.is_empty() => {
            // SAFETY: as above; only the length field is written.
            #[allow(unsafe_code)]
            unsafe {
                (*out).len = answer.len();
            }
            HostError::TooLarge.code()
        }
        Ok(answer) => {
            if !answer.is_empty() {
                // SAFETY: `buf.ptr` is not null and the library gave `cap`
                // writable bytes; `answer.len()` is at most `cap`, and the two
                // regions cannot overlap because `answer` is the host's.
                #[allow(unsafe_code)]
                unsafe {
                    std::ptr::copy_nonoverlapping(answer.as_ptr(), buf.ptr, answer.len());
                }
            }
            // SAFETY: as above; only the length field is written.
            #[allow(unsafe_code)]
            unsafe {
                (*out).len = answer.len();
            }
            i32::try_from(answer.len()).unwrap_or(i32::MAX)
        }
    }
}

/// `call(ctx, op, input, out)` of the host table.
pub extern "C" fn host_call(
    _ctx: *mut c_void,
    op: OssSlice,
    input: OssSlice,
    out: *mut OssBuf,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| run(op, input, out))).unwrap_or(HostError::Failed.code())
}

fn state<'a>(ctx: *mut c_void) -> Option<&'a HostState> {
    if ctx.is_null() {
        return None;
    }
    // SAFETY: `ctx` is the pointer the loader made from a `HostState` it
    // leaked and never frees, so it is valid for the life of the process; a
    // library cannot be given another.
    #[allow(unsafe_code)]
    Some(unsafe { &*ctx.cast::<HostState>() })
}

fn layout(size: usize, align: usize) -> Option<Layout> {
    if size == 0 || align == 0 || align > MAX_ALIGN || !align.is_power_of_two() {
        return None;
    }
    Layout::from_size_align(size, align).ok()
}

/// `alloc(ctx, size, align)` of the host table: null when refused.
pub extern "C" fn host_alloc(ctx: *mut c_void, size: usize, align: usize) -> *mut u8 {
    catch_unwind(AssertUnwindSafe(|| {
        let (Some(state), Some(layout)) = (state(ctx), layout(size, align)) else {
            return std::ptr::null_mut();
        };
        if !state.take(size as u64) {
            return std::ptr::null_mut();
        }
        // SAFETY: the layout has a non-zero size and a valid alignment.
        #[allow(unsafe_code)]
        let ptr = unsafe { std::alloc::alloc(layout) };
        if ptr.is_null() {
            state.give(size as u64);
        }
        ptr
    }))
    .unwrap_or(std::ptr::null_mut())
}

/// `free(ctx, ptr, size, align)` of the host table.
#[allow(
    clippy::not_unsafe_ptr_arg_deref,
    reason = "an entry of the C ABI table is a safe fn pointer; its pointers are the other side's promise"
)]
pub extern "C" fn host_free(ctx: *mut c_void, ptr: *mut u8, size: usize, align: usize) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let (Some(state), Some(layout)) = (state(ctx), layout(size, align)) else {
            return;
        };
        if ptr.is_null() {
            return;
        }
        // SAFETY: the library returns what `host_alloc` gave it with the size
        // and alignment it asked for, which is the layout used here; the ABI
        // makes anything else the library's defect.
        #[allow(unsafe_code)]
        unsafe {
            std::alloc::dealloc(ptr, layout);
        }
        state.give(size as u64);
    }));
}
