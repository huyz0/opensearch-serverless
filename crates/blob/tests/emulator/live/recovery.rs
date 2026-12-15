//! Stale clients, request failures and bounded recovery.
use super::*;
use oss_blob::emulator::hold::Release;
use std::time::Duration;

#[test]
fn stale_writer_pays_for_one_rebase_then_returns_to_one_put() {
    let (e, first) = catalog();
    let second = LiveStore::open(e.clone(), "main/").unwrap();
    create(&first, "main/indices/a", b"published");
    let before = e.meter().total();
    create(&second, "main/indices/b", b"competing");
    // Failed creation, operation ID check, tip discovery, path read, retry.
    assert_eq!(e.meter().total() - before, 5);
    let before = e.meter().total();
    create(&second, "main/indices/c", b"warm");
    assert_eq!(e.meter().total() - before, 1);
    assert_eq!(read(&first, "main/indices/b"), b"competing");
}

#[test]
fn source_read_overtaken_by_collection_restarts_before_delivery() {
    let (e, s) = catalog();
    let k = "main/segments/a#id#0/f";
    put(&s, k, b"first");
    let hold = e.hold_next(S3Op::GetRange, 1);
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| get_all(&s, k, ByteRange::Full));
        assert!(hold[0].wait_arrived(Duration::from_secs(5)));
        put(&s, k, b"second");
        let result = s.collect();
        hold[0].release(Release::Land);
        assert_eq!(result.unwrap(), (2, 1));
        assert_eq!(reader.join().unwrap().unwrap(), b"second");
    });
}

#[test]
fn stale_host_recovers_after_compaction_and_failed_upload() {
    let (e, s) = catalog();
    let k = "main/segments/a#id#0/data";
    put(&s, k, b"initial");
    let stale = LiveStore::open(e.clone(), "main/").unwrap();
    put(&s, k, b"later");
    s.collect().unwrap();
    put(&stale, k, b"last");
    assert_eq!(get_all(&s, k, ByteRange::Full).unwrap(), b"last");
    assert!(s.age_millis(k).unwrap().is_some());
    assert!(s.age_millis("main/segments/missing").unwrap().is_none());
    e.fail_next(S3Op::Put, 1);
    assert_eq!(
        s.put(k, &mut SliceSource::new(b"gone"), &mut [0; 8]),
        Err(BlobError::Unavailable)
    );
    e.throttle_next(S3Op::Put, 1);
    assert_eq!(
        s.put(k, &mut SliceSource::new(b"gone"), &mut [0; 8]),
        Err(BlobError::Throttled)
    );
    assert_eq!(
        s.create_if_absent(k, &mut SliceSource::new(b"dup"), &mut [0; 8])
            .unwrap(),
        oss_blob::CreateOutcome::AlreadyExists
    );
    put(&s, k, b"");
    assert!(get_all(&s, k, ByteRange::Full).unwrap().is_empty());
    assert!(s.head("main/live-journal-v2/1").is_err());
    assert!(s.head("main/branch-live-v1").is_err());
    assert!(!s.delete_register(k, 0).unwrap());
}

#[test]
fn runtime_keys_use_the_native_store() {
    let (_, s) = catalog();
    let k = "main/runtime/key";
    let generation = create(&s, k, b"v");
    assert_eq!(read(&s, k), b"v");
    let SwapOutcome::Applied(next) = s.swap_register(k, generation, b"x").unwrap() else {
        panic!()
    };
    assert!(s.delete_register(k, next).unwrap());
    put(&s, k, b"log");
    s.delete_many(&[k]).unwrap();
    assert!(s.head(k).unwrap().is_none());
    assert!(s.validate_key("other/key").is_err());
}

#[test]
fn damaged_control_and_stale_listing_fail_closed() {
    let (e, s) = catalog();
    put(&s, "main/indices/logs", b"x");
    let cold = LiveStore::open(e.clone(), "main/").unwrap();
    e.fail_next(S3Op::GetRange, 2);
    // LIST: an incomplete traversal cannot deliver a partial page.
    assert!(
        cold.list_prefix("main/indices/", None, 3, &mut |_, _| panic!())
            .is_err()
    );
    let marker = "main/branch-live-v1";
    let mut buf = [0; 128];
    let mut generation = e
        .read_register(marker, &mut buf)
        .unwrap()
        .unwrap()
        .generation;
    for invalid in [
        "broken",
        "0123456789abcdef0123456789abcdef\n0\nname:3:bad/index\n",
    ] {
        let SwapOutcome::Applied(g) = e
            .swap_register(marker, generation, invalid.as_bytes())
            .unwrap()
        else {
            panic!()
        };
        generation = g;
        assert!(LiveStore::open(e.clone(), "main/").is_err());
    }
}

#[test]
fn independent_s3_clients_reopen_and_branch_over_http() {
    use oss_blob::{Credentials, S3Config, S3Store, emulator::http::S3Server};
    let e = Arc::new(emulator());
    let credentials = || Credentials::new("test-access", "test-secret");
    let server = S3Server::start(e.clone(), "test-bucket", "us-east-1", credentials()).unwrap();
    let client = || {
        Arc::new(
            S3Store::new(S3Config::new(
                &server.endpoint(),
                "test-bucket",
                "us-east-1",
                credentials(),
            ))
            .unwrap(),
        )
    };
    LiveStore::initialize(&*client(), "main/").unwrap();
    let a = LiveStore::open(client(), "main/").unwrap();
    let b = LiveStore::open(client(), "main/").unwrap();
    let k = "main/indices/logs";
    let g = create(&a, k, b"one");
    let before = e.meter().total();
    b.fork("dev", None, |_| panic!()).unwrap();
    assert_eq!(e.meter().total() - before, 3);
    let before = e.meter().total();
    assert!(matches!(
        a.swap_register(k, g, b"two").unwrap(),
        SwapOutcome::Applied(_)
    ));
    assert_eq!(e.meter().total() - before, 1);
    assert_eq!(read(&b, k), b"two");
    assert_eq!(
        read(
            &LiveStore::open(client(), "main/")
                .unwrap()
                .mount("dev")
                .unwrap(),
            "indices/logs"
        ),
        b"one"
    );
}

#[test]
fn host_names_are_checked_before_any_read() {
    let (e, s) = catalog();
    let a = s.access();
    let before = e.meter().total();
    for bad in ["", "Upper", "under_score", &"a".repeat(97)] {
        assert!(
            matches!(a.recover_host(bad), Err(BlobError::InvalidArgument(_))),
            "{bad:?}"
        );
    }
    assert_eq!(e.meter().total(), before, "refused without a request");
    for good in ["a-1", "0", &"a".repeat(96)] {
        assert_eq!(a.recover_host(good), Err(BlobError::Denied), "{good:?}");
    }
}

#[test]
fn deleting_many_published_keys_records_each_deletion() {
    let (_, s) = catalog();
    let keys = ["main/segments/a#id#0/f", "main/segments/a#id#0/g"];
    for k in keys {
        put(&s, k, b"published");
    }
    s.delete_many(&keys).unwrap();
    for k in keys {
        assert!(s.head(k).unwrap().is_none(), "{k} is gone");
    }
}
