//! `oss.host_call` (docs/specs/plugin-system): a module asks the host for an
//! operation, gets the answer or a negative word, and never more than its
//! own memory, fuel and the operation's ceilings allow.

mod common;

use std::sync::{Arc, Mutex};

use common::{Parts, build};
use oss_ext::host::{Host as Called, HostError};
use oss_ext_wasm::{Host, HostConfig, Module, Unbounded};

const IMPORT: &str =
    r#"(import "oss" "host_call" (func $host (param i32 i32 i32 i32 i32 i32) (result i32)))"#;
const OP: &str = r#"(data (i32.const 2048) "state.get")"#;

/// Answers every operation with `ok:` and the input, remembering what it saw.
struct Fake {
    seen: Mutex<Vec<(String, Vec<u8>, usize)>>,
    answer: Result<Vec<u8>, HostError>,
}

impl Fake {
    fn answering(answer: Result<Vec<u8>, HostError>) -> Self {
        Self {
            seen: Mutex::new(Vec::new()),
            answer,
        }
    }
}

impl Called for Fake {
    fn call(&self, op: &str, input: &[u8], max_out: usize) -> Result<Vec<u8>, HostError> {
        self.seen
            .lock()
            .expect("seen")
            .push((op.to_owned(), input.to_vec(), max_out));
        self.answer.clone()
    }
}

/// A module that passes its input to `state.get` and echoes the answer, or
/// the negative word as four bytes. The pointers and lengths are the test's.
fn asking(op_len: u32, in_ptr: u32, out_ptr: u32, out_cap: u32) -> Vec<u8> {
    let body = format!(
        "(local $n i32) \
         (local.set $n (call $host (i32.const 2048) (i32.const {op_len}) (i32.const {in_ptr}) \
            (local.get 1) (i32.const {out_ptr}) (i32.const {out_cap}))) \
         (if (i32.lt_s (local.get $n) (i32.const 0)) \
            (then (i32.store (i32.const 131072) (local.get $n)) (local.set $n (i32.const 4)))) \
         (global.set $len (local.get $n)) (i32.const 0)"
    );
    build(&Parts {
        imports: IMPORT,
        extra: OP,
        body: Box::leak(body.into_boxed_str()),
        ..Parts::default()
    })
}

/// A module that makes one call with exactly these arguments, in a memory of
/// `pages` pages, and answers nothing.
fn raw(pages: u32, args: [u32; 6]) -> Vec<u8> {
    let [op, op_len, input, in_len, out, cap] = args;
    let body = format!(
        "(drop (call $host (i32.const {op}) (i32.const {op_len}) (i32.const {input}) \
         (i32.const {in_len}) (i32.const {out}) (i32.const {cap}))) (i32.const 0)"
    );
    build(&Parts {
        imports: IMPORT,
        extra: OP,
        memory: Box::leak(pages.to_string().into_boxed_str()),
        body: Box::leak(body.into_boxed_str()),
        ..Parts::default()
    })
}

/// How many times the host was asked when a module makes the call `args`.
fn asked(pages: u32, args: [u32; 6]) -> usize {
    let m = load(&host(), &raw(pages, args));
    let fake = Fake::answering(Ok(Vec::new()));
    m.call_with_host("t", 0, b"", &fake).expect("call");
    let n = fake.seen.lock().expect("seen").len();
    n
}

fn load(host: &Host, wasm: &[u8]) -> Module {
    host.load(wasm, Arc::new(Unbounded)).expect("loads")
}

fn host() -> Host {
    Host::new(HostConfig::default())
}

fn word(out: &[u8]) -> i32 {
    i32::from_le_bytes(out.try_into().expect("four bytes"))
}

#[test]
fn a_module_asks_the_host_and_gets_the_answer() {
    let m = load(&host(), &asking(9, 65_536, 131_072, 1024));
    let fake = Fake::answering(Ok(b"ok:hi".to_vec()));
    let out = m.call_with_host("t", 0, b"hi", &fake).expect("call");
    assert_eq!(out, b"ok:hi");
    let seen = fake.seen.lock().expect("seen");
    assert_eq!(
        seen.as_slice(),
        [("state.get".to_owned(), b"hi".to_vec(), 1024)]
    );
}

#[test]
fn each_refusal_reaches_the_module_as_its_negative_word() {
    let m = load(&host(), &asking(9, 65_536, 131_072, 1024));
    for e in [
        HostError::Unknown,
        HostError::Denied,
        HostError::Budget,
        HostError::TooLarge,
        HostError::Invalid,
        HostError::Unavailable,
        HostError::Failed,
    ] {
        let out = m
            .call_with_host("t", 0, b"x", &Fake::answering(Err(e)))
            .expect("call");
        assert_eq!(word(&out), e.code());
    }
}

#[test]
fn a_plain_call_has_no_host_to_ask() {
    let m = load(&host(), &asking(9, 65_536, 131_072, 1024));
    let out = m.call("t", 0, b"x").expect("call");
    assert_eq!(word(&out), HostError::Denied.code());
}

#[test]
fn an_answer_over_the_modules_ceiling_is_refused_not_truncated() {
    let m = load(&host(), &asking(9, 65_536, 131_072, 4));
    let fake = Fake::answering(Ok(b"12345".to_vec()));
    let out = m.call_with_host("t", 0, b"x", &fake).expect("call");
    assert_eq!(word(&out), HostError::TooLarge.code());
    assert_eq!(fake.seen.lock().expect("seen")[0].2, 4);
    let fits = Fake::answering(Ok(b"1234".to_vec()));
    assert_eq!(
        m.call_with_host("t", 0, b"x", &fits).expect("call"),
        b"1234"
    );
}

#[test]
fn a_pointer_or_length_outside_memory_is_invalid_and_the_host_is_not_asked() {
    // Memory is four 64 KiB pages: 262,144 bytes.
    for (op_len, in_ptr, out_ptr, out_cap) in [
        (33, 65_536, 131_072, 1024),
        (9, 262_144, 131_072, 1024),
        (9, 65_536, 262_144, 1024),
        (9, 65_536, 262_000, 1024),
    ] {
        let m = load(&host(), &asking(op_len, in_ptr, out_ptr, out_cap));
        let fake = Fake::answering(Ok(b"no".to_vec()));
        let out = m.call_with_host("t", 0, b"x", &fake).expect("call");
        assert_eq!(
            word(&out),
            HostError::Invalid.code(),
            "{op_len} {in_ptr} {out_ptr}"
        );
        assert!(fake.seen.lock().expect("seen").is_empty());
    }
    // The last byte of memory is inside.
    let m = load(&host(), &asking(9, 65_536, 261_000, 1024));
    let fake = Fake::answering(Ok(b"yes".to_vec()));
    m.call_with_host("t", 0, b"x", &fake).expect("call");
    assert_eq!(fake.seen.lock().expect("seen").len(), 1);
}

#[test]
fn an_op_name_of_exactly_the_longest_is_passed_and_one_more_is_not() {
    let name = "a".repeat(32);
    let data = format!(r#"(data (i32.const 2048) "{name}b")"#);
    for (len, asked) in [(32, 1), (33, 0)] {
        let body = format!(
            "(drop (call $host (i32.const 2048) (i32.const {len}) (i32.const 65536) \
             (i32.const 0) (i32.const 131072) (i32.const 8))) (i32.const 0)"
        );
        let wasm = build(&Parts {
            imports: IMPORT,
            extra: &data,
            body: &body,
            ..Parts::default()
        });
        let m = load(&host(), &wasm);
        let fake = Fake::answering(Ok(Vec::new()));
        m.call_with_host("t", 0, b"", &fake).expect("call");
        assert_eq!(fake.seen.lock().expect("seen").len(), asked, "{len}");
    }
}

#[test]
fn a_module_that_asks_forever_runs_out_of_fuel() {
    let host = Host::new(HostConfig {
        fuel: 100_000,
        deadline_ms: 60_000,
        ..HostConfig::default()
    });
    let body = "(loop $l (drop (call $host (i32.const 2048) (i32.const 9) (i32.const 65536) \
        (i32.const 0) (i32.const 131072) (i32.const 8))) (br $l)) (i32.const 0)";
    let wasm = build(&Parts {
        imports: IMPORT,
        extra: OP,
        body,
        ..Parts::default()
    });
    let m = load(&host, &wasm);
    let fake = Fake::answering(Ok(Vec::new()));
    let e = m.call_with_host("t", 0, b"", &fake).expect_err("limit");
    assert_eq!(e.detail(), "fuel exhausted");
    let asked = fake.seen.lock().expect("seen").len();
    assert!((1..=10).contains(&asked), "{asked} asks for 100000 fuel");
}

#[test]
fn a_host_call_costs_its_fuel_and_the_bytes_it_moves() {
    let host = host();
    let m = load(&host, &asking(9, 65_536, 131_072, 4096));
    let small = Fake::answering(Ok(Vec::new()));
    m.call_with_host("a", 0, b"", &small).expect("call");
    let base = host.meter().usage("a").fuel;
    assert!(base >= 10_000, "the call itself costs {base}");
    // 800 bytes in is 50 more, and 1000 bytes out is 62 more.
    let big = Fake::answering(Ok(vec![0; 1000]));
    m.call_with_host("b", 0, &[0; 800], &big).expect("call");
    let more = host.meter().usage("b").fuel.saturating_sub(base);
    assert!((112..140).contains(&more), "{more} fuel for 1800 bytes");
}

#[test]
fn each_pointer_and_length_is_checked_alone() {
    // Four pages: 262,144 bytes. Only one argument is wrong in each row.
    let ok = [2048, 9, 65_536, 4, 131_072, 8];
    assert_eq!(asked(4, ok), 1);
    for (i, bad) in [(0, 262_144), (2, 262_144), (4, 262_144)] {
        let mut args = ok;
        args[i] = bad;
        assert_eq!(asked(4, args), 0, "argument {i}");
    }
    // A range that starts inside and ends past memory is outside too.
    assert_eq!(asked(4, [2048, 9, 262_140, 5, 131_072, 8]), 0);
    assert_eq!(asked(4, [262_140, 9, 65_536, 4, 131_072, 8]), 0);
    assert_eq!(asked(4, [2048, 9, 262_140, 4, 131_072, 8]), 1);
    assert_eq!(asked(4, [2048, 9, 65_536, 4, 262_140, 5]), 0);
    assert_eq!(asked(4, [2048, 9, 65_536, 4, 262_140, 4]), 1);
}

#[test]
fn an_input_of_exactly_four_mib_is_passed_and_one_byte_more_is_not() {
    // 80 pages (5 MiB) hold the input after the 64 KiB the regions start at.
    let four_mib = 4 * 1024 * 1024;
    assert_eq!(asked(80, [2048, 9, 65_536, four_mib, 131_072, 8]), 1);
    assert_eq!(asked(80, [2048, 9, 65_536, four_mib + 1, 131_072, 8]), 0);
}
