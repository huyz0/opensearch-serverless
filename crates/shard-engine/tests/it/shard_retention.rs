//! Shard version retention configured more narrowly than the default.

use super::*;

#[test]
fn configured_delete_retention_controls_version_conflicts() {
    for (retention, check_at, expected_conflict) in [
        (Some(10), 1_010, true),
        (Some(10), 1_011, false),
        (Some(0), 1_000, true),
        (Some(0), 1_001, false),
        (None, 1_000, false),
    ] {
        let dir = ByteBuffersDirectory::new();
        let clock = Arc::new(AtomicU64::new(1_000));
        let mut engine = shard(&dir, &clock).with_gc_deletes(retention);
        engine
            .index("a", br#"{"n":1}"#, false, &Expect::default())
            .unwrap();
        engine.delete("a", &Expect::default()).unwrap();
        clock.store(check_at, Ordering::Relaxed);
        engine.refresh().unwrap();
        let external = Expect {
            version: 2,
            version_type: VersionType::External,
            ..Expect::default()
        };
        let write = engine.index("a", br#"{"n":2}"#, false, &external);
        if expected_conflict {
            assert!(matches!(write, Err(Refused::Conflict(_))));
        } else {
            assert_eq!(write.unwrap().version, external.version);
        }
    }
}

#[test]
fn an_expired_pending_delete_still_masks_the_last_refresh() {
    let dir = ByteBuffersDirectory::new();
    let clock = Arc::new(AtomicU64::new(1_000));
    let mut engine = shard(&dir, &clock).with_gc_deletes(None);
    engine
        .index("a", br#"{"n":1}"#, false, &Expect::default())
        .unwrap();
    engine.refresh().unwrap();
    engine.delete("a", &Expect::default()).unwrap();
    assert!(engine.get("a", true).unwrap().is_none());
    assert!(engine.get("a", false).unwrap().is_some());
    let write = engine
        .index("a", br#"{"n":2}"#, true, &Expect::default())
        .unwrap();
    assert_eq!((write.outcome, write.version), (Outcome::Created, 1));
}
