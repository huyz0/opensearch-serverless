//! Arbitrary operation names, inputs and buffer sizes through the host
//! table's `call`, and arbitrary sizes and alignments through `alloc` and
//! `free` (docs/unsafe.md: a fuzz target per unsafe entry point). The first
//! byte picks the action; the rest are the operation and its input. Every
//! answer is a status within the ABI, a `call` never writes past the buffer it
//! was lent, and `alloc` and `free` keep the library's count exact.
#![no_main]

use std::ffi::c_void;

use libfuzzer_sys::fuzz_target;
use oss_ext::c_abi::{OssBuf, OssSlice};
use oss_ext::host::{Host, HostError};
use oss_ext_native::bridge::run_with;
use oss_ext_native::hostfns::{HostState, host_alloc, host_call, host_free};

/// A host that answers `len` bytes of 0xAA, as many as the input asks.
struct Echo;

impl Host for Echo {
    fn call(&self, _op: &str, input: &[u8], max_out: usize) -> Result<Vec<u8>, HostError> {
        let want = input.first().copied().map_or(0, usize::from) * 8;
        if want > max_out {
            return Err(HostError::TooLarge);
        }
        Ok(vec![0xAA; want])
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    if mode % 2 == 0 {
        let cap = usize::from(mode) * 3;
        let split = rest.len() / 2;
        let (op, input) = rest.split_at(split);
        // Guard bytes after the lent buffer show a write past `cap`.
        let mut backing = vec![0x55u8; cap + 16];
        let mut out = OssBuf {
            ptr: backing.as_mut_ptr(),
            cap,
            len: 0,
        };
        // Addresses cross to the linked thread, because a raw pointer is not `Send`.
        let (op_at, input_at, out_at) = (
            op.as_ptr() as usize,
            input.as_ptr() as usize,
            (&raw mut out) as usize,
        );
        let (op_len, input_len) = (op.len(), input.len());
        let code = run_with(&Echo, move || {
            host_call(
                std::ptr::null_mut(),
                OssSlice {
                    ptr: op_at as *const u8,
                    len: op_len,
                },
                OssSlice {
                    ptr: input_at as *const u8,
                    len: input_len,
                },
                out_at as *mut OssBuf,
            )
        })
        .expect("a link to the host");
        assert!(code >= -7, "a status the ABI knows: {code}");
        assert!(
            backing[cap..].iter().all(|b| *b == 0x55),
            "wrote past the buffer"
        );
        if code >= 0 {
            assert_eq!(out.len, usize::try_from(code).unwrap());
        }
    } else {
        // Owned by this iteration and dropped at its end: a leaked state per
        // input is what LeakSanitizer reported. The library's real state is
        // leaked once on purpose, so the fuzz run must not copy that here.
        let state = HostState::new(1 << 20);
        // The host functions only ever read it through a shared reference.
        let ctx = (&raw const state).cast_mut().cast::<c_void>();
        let mut held: Vec<(*mut u8, usize, usize)> = Vec::new();
        for chunk in rest.chunks(3) {
            let size = usize::from(chunk[0]) * 17;
            let align = 1usize << (chunk.get(1).copied().unwrap_or(0) % 14);
            if chunk.get(2).is_some_and(|b| b % 4 == 0) {
                if let Some((p, s, a)) = held.pop() {
                    host_free(ctx, p, s, a);
                }
                continue;
            }
            let p = host_alloc(ctx, size, align);
            if !p.is_null() {
                assert_eq!(p as usize % align, 0, "aligned");
                held.push((p, size, align));
            }
        }
        let live: usize = held.iter().map(|h| h.1).sum();
        assert_eq!(state.held(), live as u64, "the count is what is held");
        for (p, s, a) in held {
            host_free(ctx, p, s, a);
        }
        assert_eq!(state.held(), 0);
    }
});
