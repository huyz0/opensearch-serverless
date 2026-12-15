//! Live checkpoint recovery tests.
use super::*;

#[test]
fn retry_unavailable_branch_peers_without_downgrading_the_cut() {
    use oss_blob::{BlobError, Emulator, S3Op};
    let e = Arc::new(Emulator::new(32 << 20, 23));
    LiveStore::initialize_logical(&*e, "main/").unwrap();
    let source = LiveStore::open(e.clone(), "main/").unwrap().recoverable();
    for name in ["a", "b", "c", "d", "e"] {
        let result = source.fork_global(
            name,
            None,
            |_| panic!(),
            |_, _, _| Err(BlobError::Unavailable),
        );
        assert_eq!(result, Err(BlobError::Unavailable));
    }
    let restarted = LiveStore::open(e.clone(), "main/").unwrap();
    let config = NodeConfig::from_lookup(|key| match key {
        "OSS_STORE" => Some("fs".into()),
        "OSS_FS_ROOT" => Some(".".into()),
        "OSS_NODE_ID" => Some("offline".into()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".into()),
        _ => None,
    })
    .unwrap();
    recover(&restarted, &config);
    assert!(restarted.recovery_due());
    let mut pending = 0;
    restarted
        .unfinished(|_, index, global| {
            assert!(global && index.is_none());
            pending += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(pending, 5);
    restarted.request_collection();
    let before = e.meter().total();
    collect(Some(&restarted), true);
    assert_eq!(before, e.meter().total());
    e.fail_next(S3Op::Get, 1);
    collect(Some(&restarted), false);
    assert!(restarted.take_dirty());
    restarted.request_collection();
    collect(Some(&restarted), false);
    assert!(restarted.recovery_due());
}

#[test]
fn branch_administration_survives_a_lost_seed_and_rejects_scope_changes() {
    let dir = oss_testkit::TempDir::new("branch-cli-retry");
    let run = |line: &str| {
        command(
            line.split_whitespace().map(str::to_owned),
            |key| match key {
                "OSS_STORE" => Some("fs".into()),
                "OSS_FS_ROOT" => Some(dir.path().display().to_string()),
                "OSS_BRANCH_CATALOG" => Some("main/".into()),
                _ => None,
            },
        )
    };
    assert!(run("init-live main/ --versioned").is_err());
    run("init-live main/ --logical").unwrap();
    run("create dev --live-base main/ --recoverable").unwrap();
    run("create dev --live-base main/ --recoverable --via missing").unwrap();
    for line in [
        "create dev --live-base main/ --recoverable --via missing --global",
        "create dev --live-base main/ --index logs --recoverable --via missing",
        "create other --live-base main/ --via missing",
        "recover-policy 1 extra",
        "recover-host missing extra",
        "recover-host missing",
        "recover-policy 0",
        "access-status extra",
        "finish-drain 1",
        "expire dev 0",
        "purge dev",
    ] {
        assert!(run(line).is_err(), "{line}");
    }
    run("access dev logs sam read").unwrap();
    run("access dev logs sam write").unwrap();
    run("access dev logs sam revoke").unwrap();
    run("access-status").unwrap();
    run("status --after aaa").unwrap();
    run("expire dev 1").unwrap();
    run("purge dev").unwrap();
    run("gc").unwrap();
    assert!(run("gc --reclaim-metadata extra").is_err());
    assert!(run("gc --unknown").is_err());
    run("gc --reclaim-metadata").unwrap();
    assert!(run("create dev --live-base main/ --recoverable").is_err());
}

#[test]
fn malformed_descriptors_cannot_create_a_scoped_branch() {
    assert!(descriptor(Some("logs"), b"bad descriptor").is_err());
    let e = Arc::new(oss_blob::Emulator::new(8 << 20, 22));
    LiveStore::initialize(&*e, "main/").unwrap();
    let source = LiveStore::open(e, "main/").unwrap();
    source.create_register("main/indices/logs", b"bad").unwrap();
    assert!(
        source
            .fork("dev", Some("logs"), |b| descriptor(Some("logs"), b))
            .is_err()
    );
    assert!(source.mount("dev").is_err());
    source.fork("dev", None, |_| panic!()).unwrap();
    assert!(source.mount("dev").is_ok());
}
