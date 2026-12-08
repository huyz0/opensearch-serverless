//! A loaded native library: the exports it must have, the manifest it wrote
//! into a buffer the host owns, and one call into it. A library is never
//! unloaded, and its calls are serialised unless its manifest says they may
//! overlap.

use std::ffi::c_void;
use std::fmt;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use libloading::Library;
use oss_ext::c_abi::{
    HOST_TABLE_SIZE_1_0, OssBuf, OssHost, OssSlice, SYMBOL_ABI, SYMBOL_CALL, SYMBOL_INIT,
    SYMBOL_MANIFEST,
};
use oss_ext::host::Host;
use oss_ext::manifest::{Allocator, Manifest, Threading};
use oss_ext::native::{Metering, NativeInstance};
use oss_ext::{
    ABI_VERSION, CallError, MAX_DESCRIPTOR_BYTES, MAX_IO_BYTES, Status, abi_accepted, status_of,
};

use crate::bridge::{self, Bounded};
use crate::hostfns::{HostState, Meter, host_alloc, host_call, host_free};
use crate::private::PrivateCopy;

type AbiFn = unsafe extern "C" fn() -> u32;
type ManifestFn = unsafe extern "C" fn(*mut OssBuf) -> i32;
type InitFn = unsafe extern "C" fn(*const OssHost, *mut *mut c_void) -> i32;
type CallFn = unsafe extern "C" fn(*mut c_void, u32, OssSlice, *mut OssBuf) -> i32;

/// Calls after which a library that says `allocator: host` and has made no
/// host allocation is taken as not using it.
pub const METERED_AFTER_CALLS: usize = 8;

/// How much a library may hold through the host's allocator.
const ALLOC_LIMIT: u64 = 64 * 1024 * 1024;
/// How much of an output buffer a failure's detail reads.
const DETAIL_BYTES: usize = 256;

/// Why a library was not loaded.
#[derive(Debug)]
pub enum LoadError {
    /// The private copy is not what was verified.
    Copy(crate::private::CopyError),
    /// The operating system refused to load it.
    Open(String),
    /// A symbol of the ABI is missing.
    Missing(&'static str),
    /// Built for an API this host does not accept.
    Abi(oss_ext::VersionError),
    /// A library function answered a failure status.
    Failed(&'static str, i32),
    /// The manifest is refused, or is not this plugin's.
    Manifest(String),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Copy(e) => e.fmt(f),
            Self::Open(why) => write!(f, "could not be loaded: {why}"),
            Self::Missing(name) => write!(f, "does not export `{name}`"),
            Self::Abi(e) => write!(f, "plugin API refused: {e:?}"),
            Self::Failed(what, code) => write!(f, "`{what}` answered {code}"),
            Self::Manifest(why) => write!(f, "manifest refused: {why}"),
        }
    }
}

impl std::error::Error for LoadError {}

/// A library that is loaded, initialised and ready for calls.
pub struct LoadedLibrary {
    manifest_bytes: Vec<u8>,
    points: Vec<String>,
    call: CallFn,
    // The address of the plugin's instance, kept as a number so this type is
    // `Send` and `Sync` without an `unsafe impl`.
    instance: usize,
    /// Held across a call when the manifest says `serial`.
    gate: Option<Mutex<()>>,
    state: &'static HostState,
    /// How long a call may run before the library is marked stuck.
    deadline: Duration,
    /// Calls that outlived their deadline, whose threads are still running.
    /// Above zero, the library is stuck and is called no more.
    stuck: AtomicUsize,
    /// Whether the manifest says `allocator: host`.
    declares_host: bool,
    /// Calls that returned, in time.
    calls: AtomicUsize,
    /// Zeroed response buffers handed back by finished calls, so a small
    /// call does not allocate and clear its ceiling again.
    bufs: Arc<BufPool>,
}

/// Response buffers up to [`POOLED_BUF_BYTES`], at most [`POOLED_BUFS`] kept.
type BufPool = Mutex<Vec<Vec<u8>>>;

/// The most bytes of idle response buffers a library keeps (one default
/// ceiling): they sit outside the Extensions pool, so this is the bound.
const POOLED_BYTES: usize = 4 * 1024 * 1024;

/// The most buffers kept.
const POOLED_BUFS: usize = 4;

/// The deadline of a call when none is set.
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(5);

impl fmt::Debug for LoadedLibrary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoadedLibrary")
            .field("points", &self.points)
            .finish_non_exhaustive()
    }
}

fn symbol<T: Copy>(lib: &ManuallyDrop<Library>, name: &'static str) -> Result<T, LoadError> {
    let mut with_nul = name.as_bytes().to_vec(); // ALLOC: one symbol name per load.
    with_nul.push(0);
    // SAFETY: the type `T` is the function type the ABI gives this name; a
    // library that exports it with another signature breaks the ABI, which
    // the operator's allow-list is the answer to.
    #[allow(unsafe_code)]
    let found = unsafe { lib.get::<T>(with_nul.as_slice()) };
    found.map(|s| *s).map_err(|_| LoadError::Missing(name))
}

impl LoadedLibrary {
    /// Loads the verified private copy, judges its API, reads its manifest
    /// and starts it. `expect_id` is the id the policy named.
    ///
    /// # Errors
    ///
    /// [`LoadError`] naming the first step that failed.
    pub fn load(copy: &PrivateCopy, expect_id: &str) -> Result<Self, LoadError> {
        Self::load_metered(copy, expect_id, None)
    }

    /// [`LoadedLibrary::load`] with each byte the library takes through the
    /// host's allocator also charged to `meter`.
    ///
    /// # Errors
    ///
    /// As [`LoadedLibrary::load`].
    pub fn load_metered(
        copy: &PrivateCopy,
        expect_id: &str,
        meter: Option<Arc<dyn Meter>>,
    ) -> Result<Self, LoadError> {
        copy.verify().map_err(LoadError::Copy)?;
        // SAFETY: loading runs the library's constructors. The bytes are the
        // private copy that was just verified against the allow-list, which is
        // the trust decision ADR 0080 makes; the library is never unloaded.
        #[allow(unsafe_code)]
        let lib =
            unsafe { Library::new(copy.path()) }.map_err(|e| LoadError::Open(e.to_string()))?;
        // Whatever happens next the library stays mapped for the life of the
        // process: it cannot be unloaded soundly, and its constructors ran.
        let lib = ManuallyDrop::new(lib);
        let abi: AbiFn = symbol(&lib, SYMBOL_ABI)?;
        let manifest_fn: ManifestFn = symbol(&lib, SYMBOL_MANIFEST)?;
        let init: InitFn = symbol(&lib, SYMBOL_INIT)?;
        let call: CallFn = symbol(&lib, SYMBOL_CALL)?;
        // SAFETY: the symbol has the signature the ABI gives; it takes nothing.
        #[allow(unsafe_code)]
        let packed = unsafe { abi() };
        abi_accepted(packed).map_err(LoadError::Abi)?;
        let mut manifest_bytes = vec![0_u8; MAX_DESCRIPTOR_BYTES as usize]; // ALLOC: one manifest buffer per load.
        let mut buf = OssBuf {
            ptr: manifest_bytes.as_mut_ptr(),
            cap: manifest_bytes.len(),
            len: 0,
        };
        // SAFETY: `buf` points at `cap` writable bytes that outlive the call.
        #[allow(unsafe_code)]
        let code = unsafe { manifest_fn(&raw mut buf) };
        status_of(code)
            .ok()
            .filter(|s| *s == Status::Ok)
            .ok_or(LoadError::Failed(SYMBOL_MANIFEST, code))?;
        if buf.len > manifest_bytes.len() {
            return Err(LoadError::Manifest("longer than its buffer".into()));
        }
        manifest_bytes.truncate(buf.len);
        let manifest =
            Manifest::parse(&manifest_bytes).map_err(|e| LoadError::Manifest(format!("{e:?}")))?;
        manifest
            .for_dynamic_library()
            .map_err(|e| LoadError::Manifest(e.to_string()))?;
        if manifest.id() != expect_id {
            return Err(LoadError::Manifest(format!(
                "id `{}` is not the policy's `{expect_id}`",
                manifest.id()
            )));
        }
        let points = manifest
            .points()
            .iter()
            .map(|p| p.name().to_owned())
            .collect();
        let state: &'static HostState = Box::leak(Box::new(HostState::metered(ALLOC_LIMIT, meter)));
        let table = OssHost {
            size: HOST_TABLE_SIZE_1_0,
            version: ABI_VERSION,
            ctx: std::ptr::from_ref(state).cast_mut().cast::<c_void>(),
            call: host_call,
            alloc: host_alloc,
            free: host_free,
        };
        let mut instance: *mut c_void = std::ptr::null_mut();
        // SAFETY: `table` and `instance` are valid for the call; the library
        // copies what it keeps of the table, whose `ctx` lives forever.
        #[allow(unsafe_code)]
        let code = unsafe { init(&raw const table, &raw mut instance) };
        status_of(code)
            .ok()
            .filter(|s| *s == Status::Ok)
            .ok_or(LoadError::Failed(SYMBOL_INIT, code))?;
        Ok(Self {
            manifest_bytes,
            points,
            call,
            instance: instance as usize,
            gate: (manifest.threading() == Some(Threading::Serial)).then(|| Mutex::new(())),
            bufs: Arc::new(Mutex::new(Vec::new())),
            state,
            deadline: DEFAULT_DEADLINE,
            stuck: AtomicUsize::new(0),
            declares_host: manifest.allocator() == Allocator::Host,
            calls: AtomicUsize::new(0),
        })
    }

    /// The library with calls bounded by `deadline` instead of
    /// [`DEFAULT_DEADLINE`].
    #[must_use]
    pub fn with_deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }

    /// How long a call may run before the library is marked stuck.
    pub fn deadline(&self) -> Duration {
        self.deadline
    }

    /// Calls that outlived their deadline and whose threads were left
    /// running; above zero, every call is refused 503 at once.
    pub fn stuck_calls(&self) -> usize {
        self.stuck.load(Ordering::SeqCst)
    }

    /// Bytes the library holds through the host's allocator.
    pub fn allocated(&self) -> u64 {
        self.state.held()
    }

    /// Allocations the library made through the host's `alloc`.
    pub fn host_allocs(&self) -> u64 {
        self.state.allocs()
    }

    /// Whether the library's heap is not seen: its manifest does not say
    /// `allocator: host`, or it does and the library made no host allocation
    /// by the time its first [`METERED_AFTER_CALLS`] calls returned. Metering is cooperative: a library
    /// that allocates outside the global allocator is not seen either way.
    pub fn unmetered(&self) -> bool {
        !self.declares_host
            || (self.calls.load(Ordering::SeqCst) >= METERED_AFTER_CALLS && self.host_allocs() == 0)
    }
}

/// One call into the library: `call` and `instance` are what the load
/// found and `init` gave, and both stay valid for the life of the process
/// because a library is never unloaded.
fn invoke(
    call: CallFn,
    instance: usize,
    point: u32,
    input: &[u8],
    cap: usize,
    pool: &BufPool,
) -> Result<Vec<u8>, CallError> {
    let mut out = take_buf(pool, cap);
    let mut buf = OssBuf {
        ptr: out.as_mut_ptr(),
        cap,
        len: 0,
    };
    let slice = OssSlice {
        ptr: input.as_ptr(),
        len: input.len(),
    };
    let instance = instance as *mut c_void;
    // SAFETY: `instance` is what `init` gave and the library is never
    // unloaded; `slice` and `buf` are owned by this frame and valid for the
    // whole call; a `serial` library's gate is held by the caller, and a
    // stuck library is never called again, so no second call overlaps one
    // that outlived its deadline.
    #[allow(unsafe_code)]
    let code = unsafe { call(instance, point, slice, &raw mut buf) };
    let status = status_of(code).map_err(CallError::malformed)?;
    let result = if status != Status::Ok {
        let n = buf.len.min(DETAIL_BYTES).min(cap);
        let detail = out.get(..n).unwrap_or_default();
        Err(CallError::from_status(status, detail))
    } else if buf.len > cap {
        Err(CallError::malformed_because(
            "output length past its buffer",
        ))
    } else {
        Ok(out.get(..buf.len).unwrap_or_default().to_vec()) // ALLOC: the library's answer, at most the reserved ceiling.
    };
    give_buf(pool, out);
    result
}

/// A buffer of at least `cap` zero-or-library-written bytes: the smallest
/// kept one that fits, else a new zeroed one.
fn take_buf(pool: &BufPool, cap: usize) -> Vec<u8> {
    let kept = {
        let mut kept = pool
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let at = kept
            .iter()
            .enumerate()
            .filter(|(_, b)| b.len() >= cap)
            .min_by_key(|(_, b)| b.len())
            .map(|(i, _)| i);
        at.map(|i| kept.swap_remove(i))
    };
    kept.unwrap_or_else(|| vec![0_u8; cap]) // ALLOC: the caller's reserved response ceiling.
}

/// Keeps `buf` for a later call when the pool has room under its byte cap.
fn give_buf(pool: &BufPool, buf: Vec<u8>) {
    let mut kept = pool
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let held: usize = kept.iter().map(Vec::len).sum();
    if kept.len() < POOLED_BUFS && held.saturating_add(buf.len()) <= POOLED_BYTES {
        kept.push(buf);
    }
}

impl NativeInstance for LoadedLibrary {
    fn manifest(&self) -> Vec<u8> {
        self.manifest_bytes.clone()
    }

    fn metering(&self) -> Option<Metering> {
        Some(Metering {
            host_allocs: self.host_allocs(),
            held_bytes: self.allocated(),
            unmetered: self.unmetered(),
        })
    }

    fn call(&self, point: &str, input: &[u8], max_out: usize) -> Result<Vec<u8>, CallError> {
        self.call_host(point, input, max_out, &oss_ext::host::NoHost)
    }

    fn call_host(
        &self,
        point: &str,
        input: &[u8],
        max_out: usize,
        host: &dyn Host,
    ) -> Result<Vec<u8>, CallError> {
        let index = self
            .points
            .iter()
            .position(|p| p == point)
            .and_then(|i| u32::try_from(i).ok())
            .ok_or_else(|| CallError::from_status(Status::Unsupported, b""))?;
        let cap = max_out.min(MAX_IO_BYTES as usize);
        let _one = self
            .gate
            .as_ref()
            .map(|g| g.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        // Checked after the gate, so a serial call that waited on it while
        // the call holding it went stuck does not enter either: the stuck
        // call's thread still runs.
        if self.stuck_calls() > 0 {
            return Err(CallError::unavailable(
                "the plugin is stuck: a call outlived its deadline",
            ));
        }
        // The call's thread may outlive this frame, so it owns its input.
        let owned = input.to_vec(); // ALLOC: the request body, already bounded and reserved by the route.
        let (call, instance) = (self.call, self.instance);
        let pool = Arc::clone(&self.bufs);
        match bridge::run_bounded(host, self.deadline, move || {
            invoke(call, instance, index, &owned, cap, &pool)
        }) {
            Bounded::Done(result) => {
                self.calls.fetch_add(1, Ordering::SeqCst);
                result
            }
            Bounded::Panicked => Err(CallError::trap("the library panicked")),
            Bounded::Late => {
                self.stuck.fetch_add(1, Ordering::SeqCst);
                Err(CallError::unavailable(
                    "the plugin is stuck: a call outlived its deadline",
                ))
            }
        }
    }
}

#[cfg(test)]
mod buffer_tests {
    use super::*;

    #[test]
    fn a_kept_buffer_serves_a_smaller_ceiling() {
        let pool = Mutex::new(Vec::new());
        let first = take_buf(&pool, 4096);
        let at = first.as_ptr();
        give_buf(&pool, first);
        let again = take_buf(&pool, 128);
        assert_eq!(again.as_ptr(), at);
        assert!(take_buf(&pool, 128).len() == 128);
    }

    #[test]
    fn idle_buffers_stay_under_their_byte_and_count_caps() {
        let pool = Mutex::new(Vec::new());
        give_buf(&pool, vec![0; POOLED_BYTES + 1]);
        assert!(pool.lock().unwrap().is_empty());
        for _ in 0..POOLED_BUFS + 4 {
            give_buf(&pool, vec![0; 16]);
        }
        assert_eq!(pool.lock().unwrap().len(), POOLED_BUFS);
        give_buf(&pool, vec![0; POOLED_BYTES]);
        assert_eq!(pool.lock().unwrap().len(), POOLED_BUFS);
    }
}
