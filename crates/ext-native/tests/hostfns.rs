//! The host table's functions (docs/specs/plugin-system, slice 5): every
//! pointer and length a library passes is checked before it is used.

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::Mutex;

use oss_ext::c_abi::{OssBuf, OssSlice};
use oss_ext::host::{Host, HostError};
use oss_ext_native::bridge::run_with;
use oss_ext_native::hostfns::{
    HostState, MAX_ALIGN, MAX_HOST_BYTES, MAX_OP_BYTES, host_alloc, host_call, host_free,
};

struct Fixed(
    Mutex<Vec<(String, usize, usize)>>,
    Result<Vec<u8>, HostError>,
);

impl Host for Fixed {
    fn call(&self, op: &str, input: &[u8], max_out: usize) -> Result<Vec<u8>, HostError> {
        self.0
            .lock()
            .expect("log")
            .push((op.to_owned(), input.len(), max_out));
        self.1.clone()
    }
}

fn slice(bytes: &[u8]) -> OssSlice {
    OssSlice {
        ptr: bytes.as_ptr(),
        len: bytes.len(),
    }
}

/// Runs `host_call` on a thread linked to `host`. Pointers cross threads as
/// addresses and are rebuilt inside, because a raw pointer is not `Send`.
fn on_link(host: &Fixed, op: OssSlice, input: OssSlice, out: *mut OssBuf) -> i32 {
    let (op, input, out) = (
        (op.ptr as usize, op.len),
        (input.ptr as usize, input.len),
        out as usize,
    );
    run_with(host, move || {
        let op = OssSlice {
            ptr: op.0 as *const u8,
            len: op.1,
        };
        let input = OssSlice {
            ptr: input.0 as *const u8,
            len: input.1,
        };
        host_call(null_mut(), op, input, out as *mut OssBuf)
    })
    .expect("ran")
}

fn asked(host: &Fixed, op: OssSlice, input: OssSlice, buf: &mut OssBuf) -> i32 {
    on_link(host, op, input, std::ptr::from_mut(buf))
}

fn ok(bytes: &[u8]) -> Fixed {
    Fixed(Mutex::new(Vec::new()), Ok(bytes.to_vec()))
}

#[test]
fn an_answer_is_copied_into_the_librarys_buffer_and_its_length_is_the_return() {
    let host = ok(b"answer");
    let mut space = [0_u8; 16];
    let mut buf = OssBuf {
        ptr: space.as_mut_ptr(),
        cap: 16,
        len: 0,
    };
    assert_eq!(asked(&host, slice(b"state.get"), slice(b"k"), &mut buf), 6);
    assert_eq!((buf.len, &space[..6]), (6, &b"answer"[..]));
    assert_eq!(
        host.0.lock().expect("log").as_slice(),
        [("state.get".to_owned(), 1, 16)]
    );
    // Exactly the capacity fits; one more does not and reports what it needed.
    let mut exact = [0_u8; 6];
    let mut buf = OssBuf {
        ptr: exact.as_mut_ptr(),
        cap: 6,
        len: 0,
    };
    assert_eq!(asked(&host, slice(b"x"), slice(b""), &mut buf), 6);
    let mut small = [0_u8; 5];
    let mut buf = OssBuf {
        ptr: small.as_mut_ptr(),
        cap: 5,
        len: 0,
    };
    assert_eq!(
        asked(&host, slice(b"x"), slice(b""), &mut buf),
        HostError::TooLarge.code()
    );
    assert_eq!((buf.len, small), (6, [0; 5]));
}

#[test]
fn an_empty_answer_needs_no_buffer_and_a_non_empty_one_needs_one() {
    let empty = ok(b"");
    let mut buf = OssBuf {
        ptr: null_mut(),
        cap: 0,
        len: 9,
    };
    assert_eq!(asked(&empty, slice(b"x"), slice(b""), &mut buf), 0);
    assert_eq!(buf.len, 0);
    let some = ok(b"a");
    let mut buf = OssBuf {
        ptr: null_mut(),
        cap: 8,
        len: 0,
    };
    assert_eq!(
        asked(&some, slice(b"x"), slice(b""), &mut buf),
        HostError::TooLarge.code()
    );
    assert_eq!(buf.len, 1);
}

#[test]
fn a_refusal_is_its_negative_word_and_nothing_is_written() {
    let host = Fixed(Mutex::new(Vec::new()), Err(HostError::Denied));
    let mut space = [7_u8; 4];
    let mut buf = OssBuf {
        ptr: space.as_mut_ptr(),
        cap: 4,
        len: 0,
    };
    assert_eq!(
        asked(&host, slice(b"x"), slice(b""), &mut buf),
        HostError::Denied.code()
    );
    assert_eq!((space, buf.len), ([7; 4], 0));
}

#[test]
fn the_name_and_the_input_are_held_to_their_ceilings_and_their_pointers_checked() {
    let host = ok(b"");
    let mut space = [0_u8; 4];
    let mut buf = OssBuf {
        ptr: space.as_mut_ptr(),
        cap: 4,
        len: 0,
    };
    let invalid = HostError::Invalid.code();
    let name = vec![b'a'; MAX_OP_BYTES + 1];
    assert_eq!(asked(&host, slice(&name), slice(b""), &mut buf), invalid);
    assert_eq!(
        asked(&host, slice(&name[..MAX_OP_BYTES]), slice(b""), &mut buf),
        0
    );
    // A length past the ceiling is refused before its pointer is read.
    let huge = OssSlice {
        ptr: space.as_ptr(),
        len: MAX_HOST_BYTES + 1,
    };
    assert_eq!(asked(&host, slice(b"x"), huge, &mut buf), invalid);
    // Not UTF-8, a null pointer with a length, a null output.
    assert_eq!(
        asked(&host, slice(&[0xff, 0xfe]), slice(b""), &mut buf),
        invalid
    );
    let nul = OssSlice {
        ptr: null(),
        len: 3,
    };
    assert_eq!(asked(&host, nul, slice(b""), &mut buf), invalid);
    assert_eq!(asked(&host, slice(b"x"), nul, &mut buf), invalid);
    assert_eq!(on_link(&host, slice(b"x"), slice(b""), null_mut()), invalid);
    // The ceiling itself passes through to the host.
    let big = vec![0_u8; MAX_HOST_BYTES];
    assert_eq!(asked(&host, slice(b"x"), slice(&big), &mut buf), 0);
    assert_eq!(
        host.0.lock().expect("log").last().expect("asked").1,
        MAX_HOST_BYTES
    );
}

#[test]
fn an_operation_on_a_thread_no_call_started_is_denied() {
    let mut buf = OssBuf {
        ptr: null_mut(),
        cap: 0,
        len: 0,
    };
    let r = host_call(null_mut(), slice(b"x"), slice(b""), &raw mut buf);
    assert_eq!(r, HostError::Denied.code());
}

fn ctx(state: &'static HostState) -> *mut c_void {
    std::ptr::from_ref(state).cast_mut().cast()
}

fn state(limit: u64) -> &'static HostState {
    Box::leak(Box::new(HostState::new(limit)))
}

#[test]
fn the_allocator_grants_up_to_its_limit_and_takes_back_what_is_freed() {
    let s = state(100);
    let a = host_alloc(ctx(s), 60, 8);
    assert!(!a.is_null());
    assert_eq!(s.held(), 60);
    assert!(host_alloc(ctx(s), 41, 8).is_null());
    assert_eq!(s.held(), 60);
    let b = host_alloc(ctx(s), 40, 8);
    assert!(!b.is_null());
    assert_eq!(s.held(), 100);
    host_free(ctx(s), a, 60, 8);
    host_free(ctx(s), b, 40, 8);
    assert_eq!(s.held(), 0);
}

#[test]
fn the_allocator_refuses_what_it_cannot_describe_and_free_ignores_it() {
    let s = state(1 << 20);
    assert!(host_alloc(null_mut(), 8, 8).is_null());
    assert!(host_alloc(ctx(s), 0, 8).is_null());
    assert!(host_alloc(ctx(s), 8, 0).is_null());
    assert!(host_alloc(ctx(s), 8, 3).is_null());
    assert!(host_alloc(ctx(s), 8, MAX_ALIGN * 2).is_null());
    let p = host_alloc(ctx(s), 8, MAX_ALIGN);
    assert!(!p.is_null());
    assert_eq!(p as usize % MAX_ALIGN, 0);
    // Freeing null, with a bad layout, or with no state changes nothing.
    host_free(ctx(s), null_mut(), 8, 8);
    host_free(ctx(s), p, 0, 8);
    host_free(null_mut(), p, 8, MAX_ALIGN);
    assert_eq!(s.held(), 8);
    host_free(ctx(s), p, 8, MAX_ALIGN);
    assert_eq!(s.held(), 0);
    // More freed than held saturates at zero rather than wrapping.
    let q = host_alloc(ctx(s), 8, 8);
    host_free(ctx(s), q, 8, 8);
    assert_eq!(s.held(), 0);
}

#[test]
fn the_ceilings_are_the_documented_sizes() {
    assert_eq!(MAX_HOST_BYTES, 4 * 1024 * 1024);
    assert_eq!(MAX_HOST_BYTES, 4_194_304);
}

/// A meter of `cap` bytes that records what is charged.
struct Pool {
    cap: u64,
    used: std::sync::atomic::AtomicU64,
}

impl oss_ext_native::hostfns::Meter for Pool {
    fn take(&self, bytes: u64) -> bool {
        use std::sync::atomic::Ordering;
        let now = self.used.load(Ordering::SeqCst);
        if now.saturating_add(bytes) > self.cap {
            return false;
        }
        self.used.store(now.saturating_add(bytes), Ordering::SeqCst);
        true
    }

    fn give(&self, bytes: u64) {
        self.used
            .fetch_sub(bytes, std::sync::atomic::Ordering::SeqCst);
    }
}

#[test]
fn a_metered_allocation_is_charged_to_the_pool_and_refused_past_it() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    let pool = Arc::new(Pool {
        cap: 64,
        used: AtomicU64::new(0),
    });
    let s: &'static HostState = Box::leak(Box::new(HostState::metered(
        1 << 20,
        Some(Arc::clone(&pool) as Arc<dyn oss_ext_native::hostfns::Meter>),
    )));
    let a = host_alloc(ctx(s), 48, 8);
    assert!(!a.is_null());
    assert_eq!(
        (pool.used.load(Ordering::SeqCst), s.held(), s.allocs()),
        (48, 48, 1)
    );
    // Inside the library's own limit, past the pool: refused, and nothing is kept.
    assert!(host_alloc(ctx(s), 17, 8).is_null());
    assert_eq!(
        (pool.used.load(Ordering::SeqCst), s.held(), s.allocs()),
        (48, 48, 1)
    );
    host_free(ctx(s), a, 48, 8);
    assert_eq!((pool.used.load(Ordering::SeqCst), s.held()), (0, 0));
    assert_eq!(s.allocs(), 1, "a count of allocations, not of live ones");
    assert!(format!("{s:?}").contains("metered: true"));
    // Past the library's own limit: refused before the pool is asked.
    let small: &'static HostState = Box::leak(Box::new(HostState::metered(
        8,
        Some(Arc::clone(&pool) as Arc<dyn oss_ext_native::hostfns::Meter>),
    )));
    assert!(host_alloc(ctx(small), 9, 8).is_null());
    assert_eq!(pool.used.load(Ordering::SeqCst), 0);
}
