//! Loading a real library (docs/specs/plugin-system, slice 5): the fixture
//! `plugins/echo` is built as a shared library, judged by its hash, copied
//! privately and loaded, and every path through the C ABI is driven.

use std::path::PathBuf;
use std::sync::{Mutex, Once};

use oss_ext::FailureKind;
use oss_ext::host::{Host, HostError};
use oss_ext::native::NativeInstance;
use oss_ext_native::library::{LoadError, LoadedLibrary};
use oss_ext_native::private::PrivateCopy;
use oss_ext_native::trust::{hash_reader, verified_hash};

/// Where the fixture library is, built once by cargo with the profile this
/// test was built with.
fn fixture() -> PathBuf {
    static BUILD: Once = Once::new();
    let exe = std::env::current_exe().expect("test exe");
    let profile = exe
        .ancestors()
        .nth(2)
        .expect("target/<profile>")
        .to_path_buf();
    let target = profile.parent().expect("target dir").to_path_buf();
    BUILD.call_once(|| {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let status = std::process::Command::new(cargo)
            .args(["build", "-p", "oss-plugin-echo", "--target-dir"])
            .arg(&target)
            .status()
            .expect("cargo runs");
        assert!(status.success(), "the fixture library builds");
    });
    profile.join("liboss_plugin_echo.so")
}

/// The library's bytes, read to the length its file reports.
fn library_bytes(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut bytes = vec![0u8; usize::try_from(file.metadata()?.len()).expect("fits")];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn loaded(tag: &str) -> LoadedLibrary {
    let path = fixture();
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
