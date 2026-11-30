//! The five entry points of the C ABI, generic over the plugin, each behind
//! a panic wrapper: a panic answers the module-failure status and never
//! unwinds into the host.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};

use oss_ext::c_abi::{HOST_TABLE_SIZE_1_0, OssBuf, OssHost, OssSlice, table_accepted};
use oss_ext::{ABI_VERSION, Status};

use crate::host::Host;

/// A plugin library's code: its manifest, how it starts and what a point does.
pub trait Plugin: Send + Sync + Sized + 'static {
    /// The manifest JSON the host reads before it starts the plugin.
    const MANIFEST: &'static str;

    /// Starts the plugin with the host it will call.
    ///
    /// # Errors
    ///
    /// [`Failure`]: the plugin cannot start.
    fn start(host: Host) -> Result<Self, Failure>;

    /// Runs `point` on `input` and answers the bytes for the host's buffer.
    /// Called from many threads at once up to the bulkhead; the manifest's
    /// `threading` says whether the host serialises them.
    ///
    /// # Errors
    ///
    /// [`Failure`]: the status the host reports, with an optional detail.
    fn call(&self, point: u32, input: &[u8]) -> Result<Vec<u8>, Failure>;
}

/// Why a plugin refuses a call: a status of the contract and a detail the
/// host shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The status the host reports.
    pub status: Status,
    /// Optional UTF-8 detail written into the output region.
    pub detail: String,
}

impl Failure {
    /// A failure of `status` saying why.
    pub fn new(status: Status, detail: impl Into<String>) -> Self {
        Self {
            status,
            detail: detail.into(),
        }
    }
}

/// Writes `bytes` into `out` when they fit; otherwise records the length
/// needed and writes nothing.
#[allow(unsafe_code)]
fn put(out: *mut OssBuf, bytes: &[u8]) -> bool {
    // SAFETY: the host lent a valid buffer of `cap` writable bytes for this call.
    let buf = unsafe { &mut *out };
    buf.len = bytes.len();
    if bytes.len() > buf.cap {
        return false;
    }
    // SAFETY: `bytes.len()` is at most `cap`, and the two regions are separate.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf.ptr, bytes.len()) };
    true
}

/// Writes as much of `detail` as the buffer takes, for a failure status.
#[allow(unsafe_code)]
fn put_detail(out: *mut OssBuf, detail: &str) {
    // SAFETY: the host lent a valid buffer for this call.
    let cap = unsafe { (*out).cap };
    let mut end = detail.len().min(cap);
    while !detail.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    let _ = put(out, &detail.as_bytes()[..end]);
}

/// The packed plugin API the SDK was built for.
pub fn abi() -> u32 {
    ABI_VERSION
}

/// Writes the plugin's manifest into the host's buffer.
#[allow(
    clippy::not_unsafe_ptr_arg_deref,
    reason = "the host's buffer pointer is the other side's promise"
)]
pub fn manifest<P: Plugin>(out: *mut OssBuf) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if put(out, P::MANIFEST.as_bytes()) {
            Status::Ok.code()
        } else {
            Status::BufferTooSmall.code()
        }
    }))
    .unwrap_or(Status::Module.code())
}

/// Judges the host's table, starts the plugin and answers its instance.
#[allow(
    unsafe_code,
    clippy::not_unsafe_ptr_arg_deref,
    reason = "an entry of the C ABI table takes the host's pointers; they are the other side's promise"
)]
pub fn init<P: Plugin>(host: *const OssHost, instance: *mut *mut c_void) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the host passes a table valid for this call.
        let table = unsafe { &*host };
        if table_accepted(table.size, table.version, HOST_TABLE_SIZE_1_0).is_err() {
            return Status::NotInitialized.code();
        }
        crate::allocator::install(table.ctx, table.alloc, table.free);
        let handle = Host::new(table.ctx, table.call);
        match P::start(handle) {
            Ok(plugin) => {
                let raw = Box::into_raw(Box::new(plugin)).cast::<c_void>();
                // SAFETY: the host passes a valid place for the instance.
                unsafe { *instance = raw };
                Status::Ok.code()
            }
            Err(f) => f.status.code(),
        }
    }))
    .unwrap_or(Status::Module.code())
}

/// Runs one point on the instance `init` answered.
#[allow(
    unsafe_code,
    clippy::not_unsafe_ptr_arg_deref,
    reason = "an entry of the C ABI table takes the host's pointers; they are the other side's promise"
)]
pub fn call<P: Plugin>(
    instance: *mut c_void,
    point: u32,
    input: OssSlice,
    out: *mut OssBuf,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        let bytes: &[u8] = if input.len == 0 {
            &[]
        } else {
            // SAFETY: the host lent `len` readable bytes for this call.
            unsafe { std::slice::from_raw_parts(input.ptr, input.len) }
        };
        // SAFETY: `instance` is the pointer `init` made from a `Box<P>`, and
        // the host never frees it before shutdown.
        let plugin = unsafe { &*instance.cast::<P>() };
        match plugin.call(point, bytes) {
            Ok(answer) => {
                if put(out, &answer) {
                    Status::Ok.code()
                } else {
                    Status::BufferTooSmall.code()
                }
            }
            Err(f) => {
                put_detail(out, &f.detail);
                f.status.code()
            }
        }
    }))
    .unwrap_or_else(|panic| {
        let detail = panic
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "the plugin panicked".to_owned());
        let _ = catch_unwind(AssertUnwindSafe(|| put_detail(out, &detail)));
        Status::Module.code()
    })
}

/// Drops the instance `init` answered.
#[allow(
    unsafe_code,
    clippy::not_unsafe_ptr_arg_deref,
    reason = "an entry of the C ABI table takes the host's pointers; they are the other side's promise"
)]
pub fn shutdown<P: Plugin>(instance: *mut c_void) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !instance.is_null() {
            // SAFETY: `instance` came from `Box::into_raw` in `init` and is
            // dropped once, at process exit.
            drop(unsafe { Box::from_raw(instance.cast::<P>()) });
        }
    }));
}
