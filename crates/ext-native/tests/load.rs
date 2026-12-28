//! Loading a real library (docs/specs/plugin-system, slice 5): the fixture
//! `plugins/echo` is built as a shared library, judged by its hash, copied
//! privately and loaded, and every path through the C ABI is driven.

use std::path::PathBuf;
use std::sync::{Barrier, Mutex};

use oss_ext::FailureKind;
use oss_ext::host::{Host, HostError};
use oss_ext::native::NativeInstance;
use oss_ext_native::library::{LoadError, LoadedLibrary};
use oss_ext_native::private::PrivateCopy;
use oss_ext_native::trust::{hash_reader, verified_hash};

/// Where the fixture library is, built once by cargo with the profile this
/// test was built with.
fn fixture() -> PathBuf {
    built("concurrent", &[])
}

/// The fixture built with `features`, in its own target directory so two
/// flavours never overwrite each other.
fn built(flavour: &str, features: &[&str]) -> PathBuf {
    static BUILD: Mutex<Vec<String>> = Mutex::new(Vec::new());
    // A plain `cargo build` puts the fixture in the target directory's dev
    // profile; the test binary's own path depends on Cargo's build layout.
    let target = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .parent()
        .expect("target dir")
        .to_path_buf();
    let profile = target.join("debug");
    let dir = if features.is_empty() {
        target.clone()
    } else {
        target.join(format!("fixture-{flavour}"))
    };
    let mut done = BUILD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !done.iter().any(|f| f == flavour) {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let mut command = std::process::Command::new(cargo);
        command
            .args(["build", "-p", "oss-plugin-echo", "--target-dir"])
            .arg(&dir);
        if !features.is_empty() {
            command.arg("--features").arg(features.join(","));
        }
        assert!(
            command.status().expect("cargo runs").success(),
            "the fixture library builds"
        );
        done.push(flavour.to_owned());
    }
    dir.join(profile.file_name().expect("profile"))
        .join("liboss_plugin_echo.so")
}

fn library_bytes(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut bytes = vec![0u8; usize::try_from(file.metadata()?.len()).expect("fits")];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn loaded(tag: &str) -> LoadedLibrary {
    loaded_from(tag, &fixture())
}

fn loaded_from(tag: &str, path: &std::path::Path) -> LoadedLibrary {
    let path = path.to_path_buf();
    let hash = hash_reader(std::fs::File::open(&path).expect("open")).expect("hash");
    let bytes = library_bytes(&path).expect("read");
    verified_hash(&bytes, std::slice::from_ref(&hash)).expect("allowed");
    let dir =
        std::env::temp_dir().join(format!("oss-ext-native-load-{tag}-{}", std::process::id()));
    let copy = PrivateCopy::write(&dir, &hash, &bytes).expect("copy");
    LoadedLibrary::load(&copy, "echolib").expect("loads")
}

struct Answers(Mutex<Vec<String>>, Result<Vec<u8>, HostError>);

impl Host for Answers {
    fn call(&self, op: &str, _input: &[u8], max_out: usize) -> Result<Vec<u8>, HostError> {
        self.0.lock().expect("log").push(format!("{op}/{max_out}"));
        self.1.clone()
    }
}

#[test]
fn a_library_is_loaded_and_its_manifest_is_the_one_it_wrote() {
    let lib = loaded("manifest");
    let manifest = lib.read_manifest().expect("parses");
    assert_eq!(manifest.id(), "echolib");
    assert_eq!(manifest.points()[0].name(), "rest");
}

#[test]
fn a_call_goes_through_the_boundary_and_the_answer_comes_back() {
    let lib = loaded("echo");
    assert_eq!(lib.call("rest", b"echo:hello", 64).expect("call"), b"hello");
    assert_eq!(lib.call("rest", b"echo:", 64).expect("empty"), b"");
    // The answer fits exactly, and one byte over the ceiling is refused by the library.
    assert_eq!(
        lib.call("rest", b"echo:12345678", 8).expect("fits"),
        b"12345678"
    );
    let e = lib
        .call("rest", b"echo:123456789", 8)
        .expect_err("too long");
    assert_eq!(e.kind(), FailureKind::OutputTooLarge);
}

#[test]
fn a_point_the_manifest_does_not_name_is_unsupported() {
    let lib = loaded("point");
    let e = lib
        .call("lifecycle", b"echo:x", 8)
        .expect_err("unsupported");
    assert_eq!(e.kind(), FailureKind::Unsupported);
}

#[test]
fn a_failure_status_carries_its_detail_and_a_bad_status_is_malformed() {
    let lib = loaded("status");
    let e = lib.call("rest", b"fail", 64).expect_err("failed");
    assert_eq!(e.detail(), "no good");
    assert_eq!(e.kind(), FailureKind::InvalidArgument);
    let e = lib.call("rest", b"badcode", 64).expect_err("malformed");
    assert_eq!(e.kind(), FailureKind::Malformed);
    let e = lib.call("rest", b"big", 16).expect_err("past its buffer");
    assert_eq!(e.kind(), FailureKind::Malformed);
}

#[test]
fn a_library_asks_the_host_of_its_call_and_only_that_one() {
    let lib = loaded("host");
    let host = Answers(Mutex::new(Vec::new()), Ok(b"who:t1".to_vec()));
    assert_eq!(
        lib.call_host("rest", b"host:identity", 64, &host)
            .expect("answered"),
        b"who:t1"
    );
    assert_eq!(host.0.lock().expect("log").as_slice(), ["identity/64"]);
    // A refusal reaches the library as its negative word.
    let refuse = Answers(Mutex::new(Vec::new()), Err(HostError::Budget));
    let e = lib
        .call_host("rest", b"host:search", 64, &refuse)
        .expect_err("refused");
    assert_eq!(e.detail(), "host:-3");
    // Called with no host, every operation is denied.
    let e = lib.call("rest", b"host:identity", 64).expect_err("denied");
    assert_eq!(e.detail(), "host:-2");
}

#[test]
fn the_hosts_allocator_grants_up_to_its_limit_and_is_returned() {
    let lib = loaded("alloc");
    assert_eq!(lib.call("rest", b"alloc:1024", 8).expect("ok"), b"ok");
    assert_eq!(lib.allocated(), 0);
    let limit = 64 * 1024 * 1024;
    assert_eq!(
        lib.call("rest", format!("alloc:{limit}").as_bytes(), 8)
            .expect("ok"),
        b"ok"
    );
    assert_eq!(
        lib.call("rest", format!("alloc:{}", limit + 1).as_bytes(), 8)
            .expect("null"),
        b"null"
    );
    assert_eq!(lib.call("rest", b"alloc:0", 8).expect("null"), b"null");
    assert_eq!(lib.allocated(), 0);
}

#[test]
fn a_library_that_is_not_the_one_the_policy_named_is_refused() {
    let path = fixture();
    let bytes = library_bytes(&path).expect("read");
    let hash = hash_reader(bytes.as_slice()).expect("hash");
    let dir = std::env::temp_dir().join(format!("oss-ext-native-load-id-{}", std::process::id()));
    let copy = PrivateCopy::write(&dir, &hash, &bytes).expect("copy");
    let e = LoadedLibrary::load(&copy, "other").expect_err("wrong id");
    assert!(matches!(e, LoadError::Manifest(_)), "{e}");
    assert!(e.to_string().contains("is not the policy's `other`"));
}

#[test]
fn a_file_that_is_not_a_library_does_not_load() {
    let junk = b"not a shared library".to_vec();
    let hash = oss_ext_native::trust::hash_hex(&junk);
    let dir = std::env::temp_dir().join(format!("oss-ext-native-load-junk-{}", std::process::id()));
    let copy = PrivateCopy::write(&dir, &hash, &junk).expect("copy");
    let e = LoadedLibrary::load(&copy, "echolib").expect_err("not a library");
    assert!(matches!(e, LoadError::Open(_)), "{e}");
}

#[test]
fn what_a_library_keeps_is_counted_against_it() {
    let lib = loaded("hold");
    assert_eq!(lib.call("rest", b"hold:4096", 8).expect("ok"), b"ok");
    assert_eq!(lib.allocated(), 4096);
}

#[test]
fn a_loaded_library_debug_prints_its_points() {
    let lib = loaded("debug");
    let text = format!("{lib:?}");
    assert!(text.starts_with("LoadedLibrary"), "{text}");
    assert!(text.contains("points"), "{text}");
}

/// The most calls that were inside the library at once, when `threads`
/// threads each call a 300 ms sleep at the same moment.
fn most_at_once(lib: &LoadedLibrary, threads: usize) -> usize {
    let start = Barrier::new(threads);
    std::thread::scope(|s| {
        let calls: Vec<_> = (0..threads)
            .map(|_| {
                s.spawn(|| {
                    start.wait();
                    let answer = lib.call("rest", b"sleep:300", 16).expect("call");
                    String::from_utf8(answer)
                        .expect("text")
                        .parse::<usize>()
                        .expect("number")
                })
            })
            .collect();
        calls
            .into_iter()
            .map(|c| c.join().expect("joined"))
            .max()
            .expect("some")
    })
}

#[test]
fn a_concurrent_library_is_called_from_several_threads_at_once() {
    let lib = loaded("concurrent");
    assert_eq!(most_at_once(&lib, 3), 3);
}

#[test]
fn a_serial_library_is_called_one_at_a_time() {
    let path = built("serial", &["serial"]);
    let lib = loaded_from("serial", &path);
    assert_eq!(
        lib.read_manifest().expect("parses").threading(),
        Some(oss_ext::manifest::Threading::Serial)
    );
    assert_eq!(most_at_once(&lib, 3), 1);
}

// docs/specs/plugin-system AC-29: a call that outlives its deadline is
// answered 503 at the deadline, the plugin is marked stuck and its thread is
// left running and counted, and every later call is 503 at once.
#[test]
fn a_call_past_its_deadline_marks_the_library_stuck_and_later_calls_fail_at_once() {
    use std::time::{Duration, Instant};
    let lib = loaded("stuck").with_deadline(Duration::from_millis(150));
    assert_eq!(
        lib.call("rest", b"echo:fine", 16).expect("in time"),
        b"fine"
    );
    assert_eq!(lib.stuck_calls(), 0);
    let started = Instant::now();
    let e = lib
        .call("rest", b"sleep:3000", 16)
        .expect_err("past its deadline");
    let took = started.elapsed();
    assert_eq!(e.kind(), FailureKind::Unavailable, "{e:?}");
    assert_eq!(e.http_status(), 503);
    assert!(
        took >= Duration::from_millis(150),
        "answered before the deadline: {took:?}"
    );
    assert!(
        took < Duration::from_millis(1500),
        "waited on the hung call: {took:?}"
    );
    assert_eq!(lib.stuck_calls(), 1, "the hung thread is counted");
    let started = Instant::now();
    let later = lib.call("rest", b"echo:x", 16).expect_err("stuck");
    assert_eq!(later.kind(), FailureKind::Unavailable);
    assert!(later.detail().contains("stuck"), "{later:?}");
    assert!(
        started.elapsed() < Duration::from_millis(50),
        "a stuck plugin is not entered"
    );
    assert_eq!(lib.stuck_calls(), 1, "a refused call leaks nothing");
}

#[test]
fn the_deadline_is_five_seconds_unless_set() {
    use std::time::Duration;
    assert_eq!(loaded("deadline").deadline(), Duration::from_secs(5));
    assert_eq!(
        loaded("deadline2")
            .with_deadline(Duration::from_millis(7))
            .deadline(),
        Duration::from_millis(7)
    );
}

#[test]
fn a_serial_call_waiting_on_one_that_goes_stuck_is_refused_not_entered() {
    use std::time::Duration;
    let path = built("serial", &["serial"]);
    let lib = std::sync::Arc::new(
        loaded_from("serial-stuck", &path).with_deadline(Duration::from_millis(200)),
    );
    let first = {
        let lib = std::sync::Arc::clone(&lib);
        std::thread::spawn(move || lib.call("rest", b"sleep:3000", 16))
    };
    // The second call arrives while the first holds the serial gate.
    std::thread::sleep(Duration::from_millis(50));
    let second = lib.call("rest", b"sleep:3000", 16).expect_err("refused");
    assert!(first.join().expect("joins").is_err());
    assert!(second.detail().contains("stuck"), "{second:?}");
    assert_eq!(lib.stuck_calls(), 1, "the waiter never entered the library");
}

// docs/specs/plugin-system AC-31: a library that does not say `allocator:
// host` is unmetered; one that says it is metered while it allocates through
// the host, and flagged unmetered when its first calls made no host allocation.
#[test]
fn a_library_is_unmetered_unless_it_says_host_and_allocates_through_it() {
    let system = loaded("system");
    assert!(system.unmetered(), "no allocator key: system");
    let m = oss_ext::native::NativeInstance::metering(&system).expect("a library is metered");
    assert!(m.unmetered);
    let path = built("host", &["host"]);
    let host = loaded_from("host", &path);
    assert!(!host.unmetered(), "says host, no call yet");
    assert_eq!(host.call("rest", b"alloc:64", 8).expect("ok"), b"ok");
    assert!(host.host_allocs() >= 1);
    assert!(!host.unmetered(), "allocated through the host");
    let lazy = loaded_from("host-lazy", &path);
    let n = oss_ext_native::library::METERED_AFTER_CALLS;
    assert_eq!(n, 8);
    for _ in 1..n {
        assert_eq!(lazy.call("rest", b"echo:x", 8).expect("ok"), b"x");
    }
    assert!(!lazy.unmetered(), "seven calls without one: not yet judged");
    assert_eq!(lazy.call("rest", b"echo:x", 8).expect("ok"), b"x");
    assert_eq!(lazy.host_allocs(), 0);
    assert!(
        lazy.unmetered(),
        "said host, allocated nothing in its first calls"
    );
    let m = oss_ext::native::NativeInstance::metering(&lazy).expect("metered");
    assert_eq!((m.host_allocs, m.held_bytes, m.unmetered), (0, 0, true));
}
