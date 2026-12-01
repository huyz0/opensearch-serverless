//! A native library named by the policy (docs/specs/plugin-system, slice 5):
//! read once, judged by the hash the policy states, loaded privately, and
//! shown in the status route as ready or as refused with the reason.

#![cfg(feature = "plugins-native")]

use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Once};

use oss_mem::MemoryBudget;
use oss_node::lifecycle_bus::Bus;
use oss_node::plugins::{Policy, install, load_libraries};
use oss_rest::{Router, Server};

use crate::support;

/// The fixture library, built once with the profile this test was built with.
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

/// The fixture built with its `host` feature: it says `allocator: host` and
/// declares `memory_bytes` of 4096.
fn fixture_host() -> PathBuf {
    static BUILD: Once = Once::new();
    let exe = std::env::current_exe().expect("test exe");
    let profile = exe
        .ancestors()
        .nth(2)
        .expect("target/<profile>")
        .to_path_buf();
    let target = profile
        .parent()
        .expect("target dir")
        .join("fixture-node-host");
    BUILD.call_once(|| {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let status = std::process::Command::new(cargo)
            .args([
                "build",
                "-p",
                "oss-plugin-echo",
                "--features",
                "host",
                "--target-dir",
            ])
            .arg(&target)
            .status()
            .expect("cargo runs");
        assert!(status.success(), "the host fixture builds");
    });
    target
        .join(profile.file_name().expect("profile"))
        .join("liboss_plugin_echo.so")
}

fn hash_of(path: &std::path::Path) -> String {
    oss_ext_native::trust::hash_reader(std::fs::File::open(path).expect("open")).expect("hash")
}

fn scratch(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("oss-node-native-{tag}-{}", std::process::id()))
}

/// The status route's answer after the node loads `policy_text`'s libraries into `dir`.
fn status(policy_text: &str, dir: &std::path::Path) -> (serde_json::Value, Server) {
    let policy = Policy::parse(policy_text).expect("policy");
    let linked = load_libraries(&policy, dir);
    let backend: Arc<dyn oss_ext::host::Backend> = Arc::new(oss_ext::host::NoBackend);
    let router = install(
        Router::new(),
        policy_text,
        &linked,
        &backend,
        || 0,
        &Bus::default(),
    )
    .expect("installs");
    let budget = MemoryBudget::new(&support::budget_config());
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    let r = support::request(
        server.local_addr(),
        "GET",
        "/_plugins/_serverless/plugins",
        None,
    );
    (serde_json::from_str(&r.text()).expect("json"), server)
}

fn entry(id: &str, path: &std::path::Path, hash: &str) -> String {
    format!(
        r#"{{"plugins":[{{"id":"{id}","tier":"native","library":"{}","sha256":"{hash}","allow_unmetered":true,"allow_unmetered":true}}]}}"#,
        path.display()
    )
}

// docs/specs/plugin-system slice 5: the library the policy names by hash is loaded and answers calls.
#[test]
fn a_library_the_policy_names_by_hash_is_loaded_and_serves_calls() {
    let path = fixture();
    let hash = hash_of(&path);
    let dir = scratch("ok");
    let policy = Policy::parse(&entry("echolib", &path, &hash)).expect("policy");
    let linked = load_libraries(&policy, &dir);
    let plugin = linked.get("echolib").expect("registered");
    assert_eq!(plugin.call("rest", b"echo:hi", 64).expect("call"), b"hi");
    let (v, server) = status(&entry("echolib", &path, &hash), &dir);
    assert_eq!(v["plugins"][0]["state"], "ready", "{v}");
    assert_eq!(v["plugins"][0]["tier"], "native", "{v}");
    server.shutdown();
}

// docs/specs/plugin-system slice 5: a library that does not match the policy is refused alone, saying why.
#[test]
fn a_library_that_cannot_be_trusted_or_loaded_refuses_its_plugin_and_says_why() {
    let path = fixture();
    let hash = hash_of(&path);
    let reason = |text: String, tag: &str| {
        let (v, server) = status(&text, &scratch(tag));
        server.shutdown();
        assert_eq!(v["plugins"][0]["state"], "refused", "{v}");
        v["plugins"][0]["reason"]
            .as_str()
            .expect("reason")
            .to_owned()
    };
    // Another hash than the file's.
    let wrong = "ab".repeat(32);
    assert!(
        reason(entry("echolib", &path, &wrong), "hash")
            .contains("does not hash to the policy's sha256")
    );
    // A file that is not there.
    let missing = std::env::temp_dir().join("oss-node-native-no-such-library.so");
    assert!(reason(entry("echolib", &missing, &hash), "missing").contains("could not be read"));
    // A library whose manifest names another plugin.
    assert!(reason(entry("other", &path, &hash), "id").contains("is not the policy's plugin"));
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn signed_entry(id: &str, path: &std::path::Path, signer: &str, signature: &str) -> String {
    format!(
        r#"{{"plugins":[{{"id":"{id}","tier":"native","library":"{}","signer":"{signer}","signature":"{signature}","allow_unmetered":true}}]}}"#,
        path.display()
    )
}

// docs/specs/plugin-system slice 5: a library signed for its id by the policy's key loads without a pinned hash; any other signature is refused.
#[test]
fn a_library_signed_by_the_policys_key_is_loaded_and_a_wrong_signature_is_refused() {
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    let path = fixture();
    let hash = hash_of(&path);
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).expect("key");
    let key = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("key");
    let signer = hex(key.public_key().as_ref());
    let sign = |id: &str| {
        hex(key
            .sign(format!("oss-plugin-v1\0{id}\0{hash}").as_bytes())
            .as_ref())
    };

    let good = signed_entry("echolib", &path, &signer, &sign("echolib"));
    let (v, server) = status(&good, &scratch("signed"));
    server.shutdown();
    assert_eq!(v["plugins"][0]["state"], "ready", "{v}");

    // A signature made for another id is not this plugin's.
    let wrong = signed_entry("echolib", &path, &signer, &sign("other"));
    let (v, server) = status(&wrong, &scratch("signed-wrong"));
    server.shutdown();
    assert_eq!(v["plugins"][0]["state"], "refused", "{v}");
    assert!(
        v["plugins"][0]["reason"]
            .as_str()
            .expect("reason")
            .contains("is not signed by the policy's key"),
        "{v}"
    );
}

// docs/specs/plugin-system AC-29: the policy's deadline bounds a library's calls; a call past it
// marks the library stuck, and every later call is refused at once.
#[test]
fn a_library_call_past_the_policys_deadline_marks_it_stuck() {
    let path = fixture();
    let hash = hash_of(&path);
    let dir = scratch("stuck");
    let text = format!(
        r#"{{"plugins":[{{"id":"echolib","tier":"native","library":"{}","sha256":"{hash}","allow_unmetered":true,"allow_unmetered":true,"deadline_ms":150}}]}}"#,
        path.display()
    );
    let linked = load_libraries(&Policy::parse(&text).expect("policy"), &dir);
    let plugin = linked.get("echolib").expect("registered");
    assert_eq!(plugin.call("rest", b"echo:ok", 64).expect("in time"), b"ok");
    let started = std::time::Instant::now();
    let e = plugin
        .call("rest", b"sleep:3000", 64)
        .expect_err("past the deadline");
    assert_eq!(e.http_status(), 503, "{e:?}");
    assert!(started.elapsed() < std::time::Duration::from_millis(1500));
    assert!(
        plugin
            .call("rest", b"echo:ok", 64)
            .expect_err("stuck")
            .detail()
            .contains("stuck")
    );
}

// docs/specs/plugin-system AC-30: a library active at two unclean exits in a
// row under the same entry is refused as crashed twice; the node serves the
// rest, a changed entry clears it, and a clean shutdown leaves no marker.
#[test]
fn a_library_active_at_two_unclean_exits_is_refused_as_crashed_twice() {
    use oss_ext_native::guard::CrashGuard;
    use oss_node::plugins::load_guarded;
    let path = fixture();
    let hash = hash_of(&path);
    let dir = scratch("crash");
    let guard = CrashGuard::new(dir.join("guard"));
    let stuck = std::sync::Arc::new(oss_node::plugins::StuckPolicy::new(
        oss_node::plugins::NativeStuck::default(),
        || {},
    ));
    let load_guarded = |p: &Policy, d: &std::path::Path, g: &CrashGuard| {
        let host = oss_node::plugins::NativeHost {
            guard: g,
            stuck: &stuck,
            budget: None,
        };
        load_guarded(p, d, &host)
    };
    let policy = Policy::parse(&entry("echolib", &path, &hash)).expect("policy");
    let markers = || {
        std::fs::read_dir(guard.dir()).map_or(0, |d| {
            d.flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x == "active"))
                .count()
        })
    };
    // A run that loads it but never calls it leaves nothing to count.
    drop(load_guarded(&policy, &dir, &guard));
    assert_eq!(markers(), 0, "not called: not active");
    // Two runs that call it and die without a clean shutdown.
    for _ in 0..2 {
        let linked = load_guarded(&policy, &dir, &guard);
        let plugin = linked.get("echolib").expect("registered");
        assert_eq!(plugin.call("rest", b"echo:hi", 64).expect("call"), b"hi");
        assert_eq!(markers(), 1, "the first call marks it active");
    }
    let linked = load_guarded(&policy, &dir, &guard);
    let e = linked["echolib"].read_manifest().unwrap_err();
    assert!(format!("{e:?}").contains("crashed twice"), "{e:?}");
    assert_eq!(markers(), 0, "a refused library is not marked");
    // A changed entry (here its deadline) clears the refusal.
    let changed = Policy::parse(&format!(
        r#"{{"plugins":[{{"id":"echolib","tier":"native","library":"{}","sha256":"{hash}","allow_unmetered":true,"allow_unmetered":true,"deadline_ms":2000}}]}}"#,
        path.display()
    ))
    .expect("policy");
    let linked = load_guarded(&changed, &dir, &guard);
    assert!(linked["echolib"].call("rest", b"echo:x", 64).is_ok());
    assert_eq!(markers(), 1);
    assert_eq!(guard.release(), 1, "a clean shutdown removes the marker");
    assert_eq!(markers(), 0);
}

// docs/specs/plugin-system AC-29: each stuck call is reported to the node's
// stuck policy; quarantine counts the leaked threads and, at `max_stuck`,
// asks the node to exit once.
#[test]
fn stuck_calls_reach_the_stuck_policy_and_max_stuck_asks_for_exit_once() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use oss_ext_native::guard::CrashGuard;
    use oss_node::plugins::{NativeStuck, StuckAction, StuckPolicy, load_guarded};
    let path = fixture();
    let hash = hash_of(&path);
    let dir = scratch("max-stuck");
    let text = format!(
        r#"{{"plugins":[{{"id":"echolib","tier":"native","library":"{}","sha256":"{hash}","allow_unmetered":true,"allow_unmetered":true,"deadline_ms":150}}]}}"#,
        path.display()
    );
    let exits = Arc::new(AtomicU32::new(0));
    let seen = Arc::clone(&exits);
    let stuck = Arc::new(StuckPolicy::new(
        NativeStuck {
            action: StuckAction::Quarantine,
            max_stuck: 2,
        },
        move || {
            seen.fetch_add(1, Ordering::SeqCst);
        },
    ));
    let host = oss_node::plugins::NativeHost {
        guard: &CrashGuard::new(dir.join("guard")),
        stuck: &stuck,
        budget: None,
    };
    let linked = load_guarded(&Policy::parse(&text).expect("policy"), &dir, &host);
    let plugin = Arc::clone(linked.get("echolib").expect("registered"));
    // Two calls in flight at once on a concurrent library: both outlive the deadline.
    let calls: Vec<_> = (0..2)
        .map(|_| {
            let plugin = Arc::clone(&plugin);
            std::thread::spawn(move || plugin.call("rest", b"sleep:3000", 64))
        })
        .collect();
    for c in calls {
        assert_eq!(c.join().expect("joins").unwrap_err().http_status(), 503);
    }
    assert_eq!(stuck.leaked(), 2);
    assert_eq!(
        exits.load(Ordering::SeqCst),
        1,
        "max_stuck reached: exit once"
    );
    // A refused call leaks nothing more.
    assert!(plugin.call("rest", b"echo:x", 64).is_err());
    assert_eq!(stuck.leaked(), 2);
}

// docs/specs/plugin-system AC-31: a library whose manifest does not say
// `allocator: host` is refused unless its entry names `allow_unmetered`; the
// status route shows `host_allocs` and the flag; host allocations are charged
// to the `Extensions` pool and one past the pool is refused.
#[test]
fn an_unmetered_library_is_refused_unless_allowed_and_host_allocations_draw_on_the_pool() {
    use oss_ext_native::guard::CrashGuard;
    use oss_mem::{BudgetConfig, Pool};
    use oss_node::plugins::{NativeHost, NativeStuck, StuckPolicy, load_guarded};
    let path = fixture();
    let hash = hash_of(&path);
    let strict = format!(
        r#"{{"plugins":[{{"id":"echolib","tier":"native","library":"{}","sha256":"{hash}"}}]}}"#,
        path.display()
    );
    let (v, server) = status(&strict, &scratch("unmetered"));
    server.shutdown();
    assert_eq!(v["plugins"][0]["state"], "refused", "{v}");
    assert!(
        v["plugins"][0]["reason"]
            .as_str()
            .expect("reason")
            .contains("is unmetered"),
        "{v}"
    );
    let (v, server) = status(&entry("echolib", &path, &hash), &scratch("allowed"));
    server.shutdown();
    assert_eq!(v["plugins"][0]["state"], "ready", "{v}");
    assert_eq!(v["plugins"][0]["unmetered"], true, "{v}");
    assert_eq!(v["plugins"][0]["host_allocs"], 0, "{v}");
    // With a pool of 8 KiB: what the library holds is charged to it.
    let config = BudgetConfig::new(64 << 20)
        .with_pool(Pool::Extensions, 8 << 10)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let dir = scratch("pool");
    let stuck = Arc::new(StuckPolicy::new(NativeStuck::default(), || {}));
    let host = NativeHost {
        guard: &CrashGuard::new(dir.join("guard")),
        stuck: &stuck,
        budget: Some(&budget),
    };
    let policy = Policy::parse(&entry("echolib", &path, &hash)).expect("policy");
    let linked = load_guarded(&policy, &dir, &host);
    let plugin = linked.get("echolib").expect("registered");
    assert_eq!(plugin.call("rest", b"hold:4096", 64).expect("held"), b"ok");
    assert_eq!(budget.in_use(Pool::Extensions), 4096);
    assert_eq!(
        plugin.call("rest", b"alloc:8192", 64).expect("refused"),
        b"null"
    );
    assert_eq!(
        budget.in_use(Pool::Extensions),
        4096,
        "a refusal keeps nothing"
    );
    let m = plugin.metering().expect("a library is metered");
    assert_eq!((m.host_allocs, m.held_bytes, m.unmetered), (1, 4096, true));
}

// docs/specs/plugin-system AC-31: a library's declared memory_bytes is
// reserved at load, or refuses it; one that says `allocator: host` and makes
// no host allocation in its first calls is flagged unmetered and refused.
#[test]
fn the_declared_working_set_is_reserved_and_a_host_library_that_never_allocates_is_flagged() {
    use oss_ext_native::guard::CrashGuard;
    use oss_mem::{BudgetConfig, Pool};
    use oss_node::plugins::{NativeHost, NativeStuck, StuckPolicy, load_guarded};
    let path = fixture_host();
    let hash = hash_of(&path);
    let text = format!(
        r#"{{"plugins":[{{"id":"echolib","tier":"native","library":"{}","sha256":"{hash}"}}]}}"#,
        path.display()
    );
    let policy = Policy::parse(&text).expect("policy");
    let stuck = Arc::new(StuckPolicy::new(NativeStuck::default(), || {}));
    let load = |pool: usize, tag: &str| {
        let config = BudgetConfig::new(64 << 20)
            .with_pool(Pool::Extensions, pool)
            .expect("fits");
        let budget = MemoryBudget::new(&config);
        let dir = scratch(tag);
        let host = NativeHost {
            guard: &CrashGuard::new(dir.join("guard")),
            stuck: &stuck,
            budget: Some(&budget),
        };
        let linked = load_guarded(&policy, &dir, &host);
        let in_use = budget.in_use(Pool::Extensions);
        (linked, in_use, budget)
    };
    let (small, _, _) = load(2048, "ws-small");
    let e = small["echolib"].read_manifest().unwrap_err();
    assert!(format!("{e:?}").contains("declared memory_bytes"), "{e:?}");
    let (linked, in_use, budget) = load(8192, "ws-fits");
    assert_eq!(in_use, 4096, "the working set is held from load");
    let plugin = linked.get("echolib").expect("registered");
    let n = oss_ext_native::library::METERED_AFTER_CALLS;
    for _ in 0..n {
        assert_eq!(plugin.call("rest", b"echo:x", 8).expect("served"), b"x");
    }
    let e = plugin.call("rest", b"echo:x", 8).unwrap_err();
    assert_eq!(e.http_status(), 503, "{e:?}");
    assert!(e.detail().contains("is unmetered"), "{e:?}");
    assert!(plugin.metering().expect("metered").unmetered);
    drop(linked);
    assert_eq!(
        budget.in_use(Pool::Extensions),
        0,
        "dropped with the plugin"
    );
}
