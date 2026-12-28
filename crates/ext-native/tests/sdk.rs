//! A library written with `oss-plugin-sdk` (docs/specs/plugin-system, slice
//! 5): the fixture `plugins/sdk-echo` is loaded as any library is, and its
//! exports, its panic wrapper and its host handle are driven through the
//! loader.

use std::path::PathBuf;
use std::sync::Once;

use oss_ext::FailureKind;
use oss_ext::host::{Host, HostError};
use oss_ext::native::NativeInstance;
use oss_ext_native::library::LoadedLibrary;
use oss_ext_native::private::PrivateCopy;
use oss_ext_native::trust::hash_reader;

/// Where the fixture library is, built once with the profile this test uses.
fn fixture() -> PathBuf {
    static BUILD: Once = Once::new();
    // A plain `cargo build` puts the fixture in the target directory's dev
    // profile; the test binary's own path depends on Cargo's build layout.
    let target = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .parent()
        .expect("target dir")
        .to_path_buf();
    let profile = target.join("debug");
    BUILD.call_once(|| {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let status = std::process::Command::new(cargo)
            .args(["build", "-p", "oss-plugin-sdk-echo", "--target-dir"])
            .arg(&target)
            .status()
            .expect("cargo runs");
        assert!(status.success(), "the fixture library builds");
    });
    profile.join("liboss_plugin_sdk_echo.so")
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
    let dir = std::env::temp_dir().join(format!("oss-sdk-{tag}-{}", std::process::id()));
    let copy = PrivateCopy::write(&dir, &hash, &bytes).expect("copy");
    LoadedLibrary::load(&copy, "sdkecho").expect("loads")
}

struct Answer(Result<Vec<u8>, HostError>);

impl Host for Answer {
    fn call(&self, _op: &str, _input: &[u8], _max_out: usize) -> Result<Vec<u8>, HostError> {
        self.0.clone()
    }
}

#[test]
fn the_manifest_and_a_call_come_from_the_trait() {
    let lib = loaded("basic");
    assert_eq!(lib.read_manifest().expect("parses").id(), "sdkecho");
    assert_eq!(lib.call("rest", b"echo:hi", 64).expect("call"), b"hi");
    let e = lib
        .call("rest", b"echo:123456789", 8)
        .expect_err("too long");
    assert_eq!(e.kind(), FailureKind::OutputTooLarge);
}

#[test]
fn a_failure_carries_its_status_and_detail() {
    let lib = loaded("failure");
    let e = lib.call("rest", b"fail", 64).expect_err("failed");
    assert_eq!(e.kind(), FailureKind::InvalidArgument);
    assert_eq!(e.detail(), "no good");
    let e = lib.call("rest", b"nothing", 64).expect_err("unknown");
    assert_eq!(e.kind(), FailureKind::Unsupported);
}

#[test]
fn a_panic_is_the_module_failing_and_the_next_call_still_works() {
    let lib = loaded("panic");
    let e = lib.call("rest", b"panic", 64).expect_err("panicked");
    assert_eq!(e.kind(), FailureKind::ModuleFailed);
    assert_eq!(e.detail(), "the plugin panicked on purpose");
    assert_eq!(lib.call("rest", b"echo:after", 64).expect("call"), b"after");
}

#[test]
fn a_detail_longer_than_the_buffer_is_cut_to_it() {
    let lib = loaded("cut");
    let e = lib.call("rest", b"panic", 8).expect_err("panicked");
    assert_eq!(e.detail(), "the plug");
}

#[test]
fn the_host_handle_reaches_the_host_of_the_call() {
    let lib = loaded("host");
    let host = Answer(Ok(b"who:t1".to_vec()));
    assert_eq!(
        lib.call_host("rest", b"host:identity", 64, &host)
            .expect("answered"),
        b"who:t1"
    );
    let refuse = Answer(Err(HostError::Budget));
    assert_eq!(
        lib.call_host("rest", b"host:search", 64, &refuse)
            .expect("answered"),
        b"Budget"
    );
    assert_eq!(
        lib.call("rest", b"host:identity", 64).expect("denied"),
        b"Denied"
    );
}
