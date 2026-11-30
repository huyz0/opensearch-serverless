//! The SDK's entry points called directly, as a host calls them, against a
//! plugin that counts what it was asked and when it was dropped.

// ARITH: test sizes are small constants.
#![allow(clippy::arithmetic_side_effects)]

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use oss_plugin_sdk::private::{OssBuf, OssHost, OssSlice, abi, call, init, manifest, shutdown};
use oss_plugin_sdk::{Failure, Host, HostError, Plugin, Status};

/// The statics below are shared, so the tests take turns.
static TURN: Mutex<()> = Mutex::new(());
static DROPS: AtomicUsize = AtomicUsize::new(0);
/// What the fake host's `call` answers: the code it returns.
static ANSWER: AtomicUsize = AtomicUsize::new(0);

struct Counting {
    host: Host,
}

impl Drop for Counting {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

impl Plugin for Counting {
    const MANIFEST: &'static str = "{\"a\":1}";

    fn start(host: Host) -> Result<Self, Failure> {
        Ok(Self { host })
    }

    fn call(&self, _point: u32, input: &[u8]) -> Result<Vec<u8>, Failure> {
        if let Some(rest) = input.strip_prefix(b"echo:") {
            return Ok(rest.to_vec());
        }
        if input == b"fail" {
            return Err(Failure::new(Status::InvalidArgument, "a\u{e9}"));
        }
        if input == b"panic" {
            panic!("boom");
        }
        Ok(self.host.call("op", b"", 4).map_or_else(
            |e| format!("{e:?}").into_bytes(),
            |bytes| format!("ok:{}", bytes.len()).into_bytes(),
        ))
    }
}

extern "C" fn fake_call(_: *mut c_void, _: OssSlice, _: OssSlice, _: *mut OssBuf) -> i32 {
    i32::try_from(ANSWER.load(Ordering::SeqCst)).expect("small")
}

extern "C" fn fake_alloc(_: *mut c_void, _: usize, _: usize) -> *mut u8 {
    std::ptr::null_mut()
}

extern "C" fn fake_free(_: *mut c_void, _: *mut u8, _: usize, _: usize) {}

fn table() -> OssHost {
    OssHost {
        size: std::mem::size_of::<OssHost>(),
        version: oss_ext::ABI_VERSION,
        ctx: std::ptr::null_mut(),
        call: fake_call,
        alloc: fake_alloc,
        free: fake_free,
    }
}

fn answer(point_input: &[u8]) -> (i32, Vec<u8>) {
    answer_in(point_input, 16)
}

fn answer_in(point_input: &[u8], cap: usize) -> (i32, Vec<u8>) {
    let host = table();
    let mut instance: *mut c_void = std::ptr::null_mut();
    assert_eq!(init::<Counting>(&raw const host, &raw mut instance), 0);
    let mut bytes = vec![0u8; cap];
    let mut out = OssBuf {
        ptr: bytes.as_mut_ptr(),
        cap,
        len: 0,
    };
    let code = call::<Counting>(
        instance,
        0,
        OssSlice {
            ptr: point_input.as_ptr(),
            len: point_input.len(),
        },
        &raw mut out,
    );
    shutdown::<Counting>(instance);
    (code, bytes[..out.len.min(cap)].to_vec())
}

#[test]
fn shutdown_drops_the_instance_once_and_ignores_a_null_one() {
    let _turn = TURN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = DROPS.load(Ordering::SeqCst);
    let _ = answer(b"");
    assert_eq!(DROPS.load(Ordering::SeqCst), before + 1);
    shutdown::<Counting>(std::ptr::null_mut());
    assert_eq!(DROPS.load(Ordering::SeqCst), before + 1);
}

#[test]
fn a_host_answer_is_its_bytes_when_it_fits_and_a_failure_when_it_claims_more() {
    let _turn = TURN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    ANSWER.store(4, Ordering::SeqCst);
    assert_eq!(answer(b"").1, b"ok:4");
    ANSWER.store(5, Ordering::SeqCst);
    assert_eq!(
        answer(b"").1,
        format!("{:?}", HostError::Failed).into_bytes()
    );
    ANSWER.store(0, Ordering::SeqCst);
    assert_eq!(answer(b"").1, b"ok:0");
}

#[test]
fn a_table_too_small_to_read_is_refused_before_the_plugin_starts() {
    let mut host = table();
    host.size = 8;
    let mut instance: *mut c_void = std::ptr::null_mut();
    assert_eq!(init::<Counting>(&raw const host, &raw mut instance), -7);
    assert!(instance.is_null());
}

#[test]
fn the_api_and_the_manifest_are_the_sdks_and_the_plugins() {
    assert_eq!(abi(), oss_ext::ABI_VERSION);
    let mut bytes = [0u8; 7];
    let mut out = OssBuf {
        ptr: bytes.as_mut_ptr(),
        cap: 7,
        len: 0,
    };
    assert_eq!(manifest::<Counting>(&raw mut out), 0);
    assert_eq!(&bytes[..out.len], b"{\"a\":1}");
    let mut small = [0u8; 6];
    let mut out = OssBuf {
        ptr: small.as_mut_ptr(),
        cap: 6,
        len: 0,
    };
    assert_eq!(
        manifest::<Counting>(&raw mut out),
        Status::BufferTooSmall.code()
    );
    assert_eq!(out.len, 7);
    assert_eq!(small, [0u8; 6]);
}

#[test]
fn an_answer_fits_exactly_and_one_byte_over_writes_nothing() {
    let _turn = TURN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(answer_in(b"echo:abcd", 4), (0, b"abcd".to_vec()));
    let mut bytes = vec![9u8; 3];
    let mut out = OssBuf {
        ptr: bytes.as_mut_ptr(),
        cap: 3,
        len: 0,
    };
    let host = table();
    let mut instance: *mut c_void = std::ptr::null_mut();
    assert_eq!(init::<Counting>(&raw const host, &raw mut instance), 0);
    let input = b"echo:abcd";
    let code = call::<Counting>(
        instance,
        0,
        OssSlice {
            ptr: input.as_ptr(),
            len: input.len(),
        },
        &raw mut out,
    );
    shutdown::<Counting>(instance);
    assert_eq!(code, Status::BufferTooSmall.code());
    assert_eq!(out.len, 4);
    assert_eq!(bytes, [9, 9, 9]);
}

#[test]
fn a_failure_writes_its_detail_cut_at_a_character_boundary() {
    let _turn = TURN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(
        answer_in(b"fail", 8),
        (Status::InvalidArgument.code(), "a\u{e9}".into())
    );
    assert_eq!(answer_in(b"fail", 3).1, "a\u{e9}".as_bytes());
    assert_eq!(
        answer_in(b"fail", 2),
        (Status::InvalidArgument.code(), b"a".to_vec())
    );
}

#[test]
fn a_panic_is_the_module_status_with_its_message() {
    let _turn = TURN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(
        answer_in(b"panic", 16),
        (Status::Module.code(), b"boom".to_vec())
    );
}
