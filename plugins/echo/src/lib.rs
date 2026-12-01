//! A native plugin library for the loader's tests: it exports the C ABI by
//! hand and does what its input says, so a test can drive every path through
//! the boundary.
//!
//! Inputs: `echo:<bytes>` answers the bytes; `host:<op>` asks the host and
//! answers what it said; `alloc:<n>` takes and returns `n` bytes of the
//! host's allocator and answers `ok` or `null`; `sleep:<ms>` sleeps and
//! answers the most calls that were inside it at once; `hold:<n>` takes `n` bytes
//! and keeps them; `fail` answers an invalid
//! argument with a detail; `big` claims an output past its buffer; `badcode`
//! answers a status the ABI does not define.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use oss_ext::ABI_VERSION;
use oss_ext::c_abi::{HostAllocFn, HostCallFn, HostFreeFn, OssBuf, OssHost, OssSlice};

#[cfg(all(feature = "host", not(feature = "serial")))]
const MANIFEST: &[u8] = br#"{"plugin":{"id":"echolib","version":"1.0.0","api":"1.0","threading":"concurrent","allocator":"host"},"points":[{"name":"rest","version":1}],"limits":{"memory_bytes":4096}}"#;
#[cfg(not(any(feature = "serial", feature = "host")))]
const MANIFEST: &[u8] = br#"{"plugin":{"id":"echolib","version":"1.0.0","api":"1.0","threading":"concurrent"},"points":[{"name":"rest","version":1}]}"#;
#[cfg(feature = "serial")]
const MANIFEST: &[u8] = br#"{"plugin":{"id":"echolib","version":"1.0.0","api":"1.0","threading":"serial"},"points":[{"name":"rest","version":1}]}"#;

/// Calls inside `sleep:` now, and the most there have been at once.
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicUsize = AtomicUsize::new(0);

struct Table {
    ctx: usize,
    call: HostCallFn,
    alloc: HostAllocFn,
    free: HostFreeFn,
}

static HOST: OnceLock<Table> = OnceLock::new();

/// Writes `bytes` into `out` when they fit, and says how long they are.
#[allow(unsafe_code)]
fn put(out: *mut OssBuf, bytes: &[u8]) -> bool {
    // SAFETY: the host gave a valid buffer of `cap` writable bytes for this call.
    let buf = unsafe { &mut *out };
    buf.len = bytes.len();
    if bytes.len() > buf.cap {
        return false;
    }
    // SAFETY: `bytes.len()` is at most `cap`, and the regions are separate.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf.ptr, bytes.len()) };
    true
}

/// The API this library was built for.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn oss_plugin_abi() -> u32 {
    ABI_VERSION
}

/// Writes the manifest into the host's buffer.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn oss_plugin_manifest(out: *mut OssBuf) -> i32 {
    if put(out, MANIFEST) { 0 } else { -1 }
}

/// Keeps the host table and answers an instance.
#[allow(
    clippy::not_unsafe_ptr_arg_deref,
    reason = "an entry of the C ABI table is a safe fn pointer; its pointers are the other side's promise"
)]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn oss_plugin_init(host: *const OssHost, instance: *mut *mut c_void) -> i32 {
    // SAFETY: the host passes a table valid for this call.
    let table = unsafe { &*host };
    if oss_ext::c_abi::table_accepted(
        table.size,
        table.version,
        oss_ext::c_abi::HOST_TABLE_SIZE_1_0,
    )
    .is_err()
    {
        return -7;
    }
    let _ = HOST.set(Table {
        ctx: table.ctx as usize,
        call: table.call,
        alloc: table.alloc,
        free: table.free,
    });
    // SAFETY: the host passes a valid place for the instance.
    unsafe { *instance = 8 as *mut c_void };
    0
}

/// Runs one call.
#[allow(
    clippy::not_unsafe_ptr_arg_deref,
    reason = "an entry of the C ABI table is a safe fn pointer; its pointers are the other side's promise"
)]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn oss_plugin_call(
    _instance: *mut c_void,
    _point: u32,
    input: OssSlice,
    out: *mut OssBuf,
) -> i32 {
    let bytes: &[u8] = if input.len == 0 {
        &[]
    } else {
        // SAFETY: the host lent `len` readable bytes for this call.
        unsafe { std::slice::from_raw_parts(input.ptr, input.len) }
    };
    let Some(table) = HOST.get() else {
        return -7;
    };
    if let Some(rest) = bytes.strip_prefix(b"echo:") {
        return if put(out, rest) { 0 } else { -1 };
    }
    if let Some(op) = bytes.strip_prefix(b"host:") {
        // SAFETY: the host gave a valid buffer for this call.
        let buf = unsafe { &mut *out };
        let code = (table.call)(
            table.ctx as *mut c_void,
            OssSlice {
                ptr: op.as_ptr(),
                len: op.len(),
            },
            OssSlice {
                ptr: std::ptr::NonNull::dangling().as_ptr(),
                len: 0,
            },
            std::ptr::from_mut(buf),
        );
        if code >= 0 {
            return 0;
        }
        let _ = put(out, format!("host:{code}").as_bytes());
        return -6;
    }
    if let Some(ms) = bytes.strip_prefix(b"sleep:") {
        let ms: u64 = std::str::from_utf8(ms)
            .ok()
            .and_then(|t| t.parse().ok())
            .unwrap_or(0);
        let now = IN_FLIGHT.fetch_add(1, Ordering::SeqCst).saturating_add(1);
        MOST.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(ms));
        IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
        let most = MOST.load(Ordering::SeqCst).to_string();
        return if put(out, most.as_bytes()) { 0 } else { -1 };
    }
    if let Some(n) = bytes.strip_prefix(b"hold:") {
        let n: usize = std::str::from_utf8(n)
            .ok()
            .and_then(|t| t.parse().ok())
            .unwrap_or(0);
        let p = (table.alloc)(table.ctx as *mut c_void, n, 8);
        return if put(out, if p.is_null() { b"null" } else { b"ok" }) {
            0
        } else {
            -1
        };
    }
    if let Some(n) = bytes.strip_prefix(b"alloc:") {
        let n: usize = std::str::from_utf8(n)
            .ok()
            .and_then(|t| t.parse().ok())
            .unwrap_or(0);
        let p = (table.alloc)(table.ctx as *mut c_void, n, 8);
        let ok = !p.is_null();
        if ok {
            (table.free)(table.ctx as *mut c_void, p, n, 8);
        }
        return if put(out, if ok { b"ok" } else { b"null" }) {
            0
        } else {
            -1
        };
    }
    match bytes {
        b"fail" => {
            let _ = put(out, b"no good");
            -2
        }
        b"big" => {
            // SAFETY: the host gave a valid buffer for this call.
            let buf = unsafe { &mut *out };
            buf.len = buf.cap.saturating_add(1);
            0
        }
        _ => 77,
    }
}

/// Called at process exit; nothing to release.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn oss_plugin_shutdown(_instance: *mut c_void) {}
