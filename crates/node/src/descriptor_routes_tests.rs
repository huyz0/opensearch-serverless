//! Tests of `descriptor_routes`, split out for the module size limit.

use super::*;
use oss_blob::{BlobStore, Emulator};
use oss_format::{IndexRecord, mark_restoring};
use oss_meta::DeleteMode;

#[test]
fn an_index_a_restore_has_not_finished_takes_no_write() {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
    let descriptors = DescriptorStore::new(store, "", DeleteMode::Conditional).unwrap();
    let whole = IndexRecord::new("whole", "u1", 1);
    descriptors.create(&whole, 1, &mut vec![0u8; 4096]).unwrap();
    let marked = mark_restoring(None).unwrap();
    let mut half = IndexRecord::new("half", "u2", 1);
    half.settings = &marked;
    descriptors.create(&half, 1, &mut vec![0u8; 4096]).unwrap();
    let routes = DescriptorRoutes::new(descriptors, 4096);
    assert!(routes.index("whole").is_some());
    assert!(routes.index("half").is_none());
}

#[test]
fn refresh_visibility_and_search_effort_read_the_same_descriptor() {
    let mut record = IndexRecord::new("hidden", "u1", 2);
    record.mapping = Some(r#"{"_routing":{"required":true}}"#.into());
    record.settings = br#"{"index.hidden":true,"index.knn.algo_param.ef_search":"128"}"#;

    let (routing, effort) = info(&record).expect("document routing");
    assert!(routing.routing_required);
    assert_eq!(effort, Some(128));
    let (refresh, hidden) = refresh_info(&record).expect("refresh routing");
    assert!(hidden);
    assert!(!refresh.routing_required);
    assert_eq!(routing.uuid, refresh.uuid);
    assert_eq!(routing.shards, refresh.shards);

    record.settings = br#"{"index.hidden":false,"index.knn.algo_param.ef_search":"2147483648"}"#;
    assert_eq!(info(&record).expect("document routing").1, None);
    assert!(!refresh_info(&record).expect("refresh routing").1);
    record.settings = br#"{"index":{"serverless":{"copies":{"spare":"2","min":"3"}}}}"#;
    let (spared, _) = info(&record).expect("document routing");
    assert_eq!((spared.spare, spared.min_copies), (Some(2), Some(3)));
    record.settings = br#"{"index.serverless.copies.spare":"3"}"#;
    assert_eq!(info(&record).expect("document routing").0.spare, None);
}

// docs/specs/ebs-merge-copies AC-2
#[test]
fn an_indexs_merge_policy_is_read_flat_or_nested() {
    let mut record = IndexRecord::new("logs", "u1", 1);
    assert_eq!(
        info(&record).expect("routing").0.merge,
        oss_writer::bulk::IndexMergePolicy::default()
    );
    record.settings = br#"{"index.merge.policy.segments_per_tier":"4","index.merge.policy.max_merged_segment":"1gb"}"#;
    let flat = info(&record).expect("routing").0.merge;
    assert_eq!(
        (flat.segments_per_tier, flat.max_merged_segment_bytes),
        (Some(4), Some(1 << 30))
    );
    record.settings = br#"{"index":{"merge":{"policy":{"max_merge_at_once":"3"}}}}"#;
    assert_eq!(
        info(&record).expect("routing").0.merge.max_merge_at_once,
        Some(3)
    );
    // A create stores a number as a number.
    record.settings =
        br#"{"index.merge.policy.max_merge_at_once":2,"index.merge.policy.segments_per_tier":2.5}"#;
    let numbers = info(&record).expect("routing").0.merge;
    assert_eq!(
        (numbers.max_merge_at_once, numbers.segments_per_tier),
        (Some(2), Some(2))
    );
}

// docs/specs/ebs-accept AC-4
#[test]
fn an_ebs_index_takes_its_own_count_and_never_fewer_than_two() {
    let mut record = IndexRecord::new("e", "u1", 1);
    assert_eq!(info(&record).expect("routing").0.min_copies, None, "plain");
    record.settings = br#"{"index.serverless.storage.mode":"ebs"}"#;
    assert_eq!(
        info(&record).expect("routing").0.min_copies,
        Some(2),
        "unset"
    );
    assert_eq!(index_min_copies(&record), Some(2));
    record.settings =
        br#"{"index.serverless.storage.mode":"ebs","index.serverless.copies.min":"1"}"#;
    assert_eq!(
        info(&record).expect("routing").0.min_copies,
        Some(2),
        "under"
    );
    assert_eq!(index_min_copies(&record), Some(2));
    record.settings =
        br#"{"index.serverless.storage.mode":"ebs","index.serverless.copies.min":"3"}"#;
    assert_eq!(info(&record).expect("routing").0.min_copies, Some(3));
    record.settings = b"{}";
    record.format = oss_format::EBS_FORMAT;
    assert_eq!(
        info(&record).expect("routing").0.min_copies,
        Some(2),
        "format"
    );
    assert_eq!(
        index_min_copies(&record),
        Some(2),
        "the drain reads the format too"
    );
    assert_eq!(
        info(&record).expect("routing").0.copy_gate,
        Some(IndexGate::Enforce),
        "the format alone enforces the gate"
    );
    record.format = oss_format::PLAIN_FORMAT;
    record.settings = br#"{"index.serverless.storage.mode":null}"#;
    let plain = info(&record).expect("routing").0;
    assert_eq!(
        (plain.min_copies, plain.copy_gate),
        (None, None),
        "a null names no mode"
    );
}

// docs/specs/ebs-own-reopen AC-7
#[test]
fn a_lookup_the_store_fails_is_an_error_for_a_write_never_a_missing_index() {
    let emulator = Arc::new(Emulator::new(1 << 20, 1));
    let store: Arc<dyn BlobStore> = Arc::clone(&emulator) as _;
    let descriptors = DescriptorStore::new(store, "", DeleteMode::Conditional).unwrap();
    let routes = DescriptorRoutes::new(descriptors, 4096);
    assert_eq!(routes.resolve("absent", Purpose::Write), Ok(None));
    emulator.fail_next(oss_blob::S3Op::Get, 4);
    let error = routes
        .resolve("absent", Purpose::Write)
        .expect_err("not taken for a missing index");
    assert_eq!(error.kind(), oss_writer::bulk::STORE_UNAVAILABLE);
    assert!(
        routes.index("absent").is_none(),
        "a plain lookup still answers none"
    );
}

// docs/specs/ebs-own-reopen AC-7
#[test]
fn an_alias_whose_member_the_store_could_not_read_is_an_error_for_a_write() {
    use oss_blob::emulator::hold::Release;
    let emulator = Arc::new(Emulator::new(1 << 20, 1));
    let store: Arc<dyn BlobStore> = Arc::clone(&emulator) as _;
    let make = || DescriptorStore::new(Arc::clone(&store), "", DeleteMode::Conditional).unwrap();
    let writes = make();
    writes
        .create(&IndexRecord::new("logs", "u1", 1), 1, &mut vec![0u8; 4096])
        .unwrap();
    writes
        .create_alias(
            &oss_format::AliasRecord::new("a", &["logs"]),
            1,
            &mut vec![0u8; 4096],
        )
        .unwrap();
    let routes = Arc::new(DescriptorRoutes::new(make(), 4096));
    let alias_read = emulator.hold_next(oss_blob::S3Op::Get, 1).remove(0);
    let asking = Arc::clone(&routes);
    let resolved = std::thread::spawn(move || asking.resolve("a", Purpose::Write));
    assert!(alias_read.wait_arrived(std::time::Duration::from_secs(10)));
    // The alias is read; every read of its member after it fails.
    emulator.fail_next(oss_blob::S3Op::Get, 8);
    alias_read.release(Release::Land);
    let error = resolved
        .join()
        .unwrap()
        .expect_err("the alias is not taken for a missing index");
    assert_eq!(error.kind(), oss_writer::bulk::STORE_UNAVAILABLE);
    emulator.fail_next(oss_blob::S3Op::Get, 0);
    assert_eq!(
        routes
            .resolve("a", Purpose::Write)
            .map(|i| i.map(|i| i.name)),
        Ok(Some("logs".to_owned()))
    );
}

#[test]
fn a_follower_mark_counts_only_beside_its_write_block() {
    let block_of = |settings: &[u8]| {
        let mut record = IndexRecord::new("f", "u1", 1);
        record.settings = settings;
        info(&record).expect("routes").0.write_block
    };
    let leader = oss_writer::bulk::FOLLOWER_KEY;
    assert_eq!(
        block_of(format!(r#"{{"index.blocks.write":"true","{leader}":"one"}}"#).as_bytes()),
        WriteBlock::Following
    );
    // A copy whose block was lifted, or a mark naming no leader.
    assert_eq!(
        block_of(format!(r#"{{"{leader}":"one"}}"#).as_bytes()),
        WriteBlock::None
    );
    assert_eq!(
        block_of(format!(r#"{{"index.blocks.write":true,"{leader}":""}}"#).as_bytes()),
        WriteBlock::Full
    );
}
