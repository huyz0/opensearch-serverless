//! The state store seam (docs/specs/state-store/SPEC.md): the conformance
//! kit over every backend this crate has, and the adapter's request counts
//! against the direct calls.

use std::sync::Arc;

use oss_blob::emulator::http::S3Server;
use oss_blob::state::conformance::{check, check_shared, check_size_bound};
use oss_blob::state::{MeteredState, StateCounts};
use oss_blob::{
    BlobState, BlobStore, Credentials, Emulator, FsStore, MemState, Meter, S3Config, S3Op, S3Store,
    StateStore, SwapOutcome,
};
use oss_testkit::TempDir;

fn emulator() -> Arc<Emulator> {
    Arc::new(Emulator::new(64 << 20, 1))
}

#[test]
fn blob_state_over_the_emulator_passes() {
    let store = emulator();
    check(&BlobState::new(store.clone()), "conf/").unwrap();
    check_size_bound(&BlobState::new(store.clone()), "conf/").unwrap();
    check_shared(
        &BlobState::new(store.clone()),
        &BlobState::new(store),
        "conf/",
    )
    .unwrap();
}

#[test]
fn blob_state_over_the_s3_client_passes() {
    let creds = Credentials::new("test-access", "test-secret");
    let server = S3Server::start(emulator(), "test-bucket", "us-east-1", creds.clone()).unwrap();
    let client = || {
        let c = S3Config::new(
            &server.endpoint(),
            "test-bucket",
            "us-east-1",
            creds.clone(),
        );
        BlobState::new(Arc::new(S3Store::new(c).unwrap()))
    };
    check(&client(), "conf/").unwrap();
    check_size_bound(&client(), "conf/").unwrap();
    check_shared(&client(), &client(), "conf/").unwrap();
}

#[test]
fn blob_state_over_the_fs_store_passes() {
    let dir = TempDir::new("state-conformance");
    let client = || BlobState::new(Arc::new(FsStore::new(dir.path()).unwrap()));
    check(&client(), "conf/").unwrap();
    check_size_bound(&client(), "conf/").unwrap();
    check_shared(&client(), &client(), "conf/").unwrap();
}

#[test]
fn mem_state_passes() {
    let state = MemState::new(64 << 20);
    check(&state, "conf/").unwrap();
    check_size_bound(&state, "conf/").unwrap();
    assert_eq!(state.bytes(), 0);
}

// docs/specs/ebs-cost-meter AC-1
#[test]
fn metered_state_over_a_shared_store_passes() {
    let inner: Arc<dyn StateStore> = Arc::new(MemState::new(64 << 20));
    let counts = Arc::new(StateCounts::new("memory"));
    let metered = || MeteredState::new(Arc::clone(&inner), Arc::clone(&counts));
    check(&metered(), "conf/").unwrap();
    check_size_bound(&metered(), "conf/").unwrap();
    check_shared(&metered(), &metered(), "conf/").unwrap();
    assert!(counts.total() > 0);
}

fn counted<T>(meter: &Meter, work: impl FnOnce() -> T) -> (T, Vec<(S3Op, u64)>) {
    let before = S3Op::ALL.map(|op| meter.count(op));
    let out = work();
    let added = S3Op::ALL
        .iter()
        .zip(before)
        .map(|(op, b)| (*op, meter.count(*op).saturating_sub(b)))
        .filter(|(_, n)| *n > 0)
        .collect();
    (out, added)
}

fn applied(outcome: SwapOutcome) -> u64 {
    match outcome {
        SwapOutcome::Applied(g) => g,
        other => panic!("expected applied, got {other:?}"),
    }
}

#[test]
fn the_adapter_makes_the_requests_the_direct_call_makes() {
    let store = emulator();
    let direct: &dyn BlobStore = store.as_ref();
    let state = BlobState::new(Arc::clone(&store) as Arc<dyn BlobStore>);
    let meter = state.store().meter();
    let mut buf = [0u8; 64];

    let (ga, d) = counted(meter, || {
        applied(direct.create_register("d/a", b"v").unwrap())
    });
    let (gb, s) = counted(meter, || applied(state.create("s/a", b"v").unwrap()));
    assert_eq!(d, s, "create");
    assert!(!d.is_empty());

    let (_, d) = counted(meter, || direct.read_register("d/a", &mut buf).unwrap());
    let (_, s) = counted(meter, || state.read("s/a", &mut buf).unwrap());
    assert_eq!(d, s, "read");

    let (ga, d) = counted(meter, || {
        applied(direct.swap_register("d/a", ga, b"w").unwrap())
    });
    let (gb, s) = counted(meter, || applied(state.swap("s/a", gb, b"w").unwrap()));
    assert_eq!(d, s, "swap");

    let (_, d) = counted(meter, || {
        // LIST: the direct call the adapter is compared with.
        direct.list_prefix("d/", None, 10, &mut |_, _| {}).unwrap()
    });
    let (_, s) = counted(meter, || {
        // LIST: through the adapter, compared with the direct call.
        state.list("s/", None, 10, &mut |_, _| {}).unwrap()
    });
    assert_eq!(d, s, "list");
    assert_eq!(s, [(S3Op::List, 1)]);

    let (_, d) = counted(meter, || {
        assert!(direct.delete_register("d/a", ga).unwrap())
    });
    let (_, s) = counted(meter, || assert!(state.delete("s/a", gb).unwrap()));
    assert_eq!(d, s, "delete");
    assert!(format!("{state:?}").starts_with("BlobState"));
}
