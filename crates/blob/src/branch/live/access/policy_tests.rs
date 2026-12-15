//! Policy key classification, cleanup arming and recorded redo entries (`#[cfg(test)]`).
use super::tests::setup;
use super::*;

#[test]
fn policy_keys_and_cleanup_need_a_supervisor_and_an_armed_owner() {
    assert!(policy("cluster/config/settings"));
    assert!(policy("security/roles/_version"));
    assert!(policy("shards/security/a/_version"));
    assert!(!policy("shards/security/a/other"));
    assert!(!policy("shards/logs/a/_version"));
    assert!(!policy("cluster/config/other"));
    let e = Arc::new(crate::Emulator::new(16 << 20, 19));
    LiveStore::initialize(&*e, "main/").unwrap();
    assert!(!LiveStore::open(e, "main/").unwrap().is_supervised());
    let (_, live, _) = setup();
    let blob = "main/security/roles/blob-1";
    assert_eq!(live.check_cleanup(blob), Err(BlobError::Denied));
    let owner = live.access().fence(Duration::ZERO).unwrap();
    assert!(
        live.check_cleanup(blob).is_ok(),
        "the armed owner may clean up"
    );
    drop(owner);
}

#[test]
fn a_recorded_grant_must_name_a_full_grant_id() {
    let (e, live, _) = setup();
    let a = live.access();
    for suffix in ["ab", &"g".repeat(64)] {
        let mut redo = b"o1\nmain/branch-live-v1-access-grant-".to_vec();
        redo.extend_from_slice(suffix.as_bytes());
        redo.extend_from_slice(b"\n");
        redo.extend_from_slice(&0u64.to_le_bytes());
        let key = a.redo_key();
        let generation = e
            .read_register(&key, &mut [0; 256])
            .unwrap()
            .map_or(0, |r| r.generation);
        assert!(matches!(
            e.swap_register(&key, generation, &redo).unwrap(),
            SwapOutcome::Applied(_)
        ));
        assert_eq!(a.settle("o1"), Err(BAD), "{suffix:?}");
    }
}
