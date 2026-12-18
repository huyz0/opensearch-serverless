//! docs/specs/unit-split-build: refusals and the requests a build makes.

use super::*;

#[test]
fn a_split_of_another_layout_or_of_a_unit_with_nothing_published_writes_nothing() {
    let (st, dynamic) = emulator();
    let scratch = TempDir::new("split-refused");
    let (layout, split) = plan();
    let after = layout.apply(split).expect("applied");
    let foreign = after.plan_split(split.left.id).expect("split");
    let refused = build(
        &dynamic,
        "",
        INDEX,
        &layout,
        foreign,
        &plain(),
        scratch.path(),
        &mut vec![0u8; 1 << 16],
        &Gate(u64::MAX),
        1,
        &mut |_, _| Ok(()),
    );
    assert!(
        matches!(refused, Err(SplitError::NotAUnit(_))),
        "{refused:?}"
    );
    assert_eq!(st.meter().count(S3Op::Put), 0);
    let empty = run(&dynamic, &plain());
    assert!(
        matches!(empty, Err(SplitError::NothingPublished(0))),
        "{empty:?}"
    );
    assert_eq!(st.meter().count(S3Op::Put), 0);
    assert!(manifest_absent(&dynamic, split.left.id) && manifest_absent(&dynamic, split.right.id));
}

fn manifest_absent(st: &Arc<dyn BlobStore>, shard: u32) -> bool {
    let key = unit(shard).manifest_key("").expect("key");
    st.read_register(&key, &mut vec![0u8; 4096])
        .expect("reads")
        .is_none()
}

#[test]
fn a_build_reads_each_parent_blob_once_and_writes_one_blob_and_one_register_a_half() {
    let (st, dynamic) = emulator();
    let (_, writes, _) = parent_writes();
    publish_parent(&dynamic, plain(), &writes);
    let (bytes, _) = manifest_of(&dynamic, 0);
    let manifest = CommitManifest::parse(&bytes).expect("manifest");
    let blobs: BTreeSet<String> = unit(0)
        .resolve("", &manifest)
        .expect("resolves")
        .into_iter()
        .map(|e| e.key)
        .collect();
    let m = st.meter();
    let before = [
        S3Op::Get,
        S3Op::GetRange,
        S3Op::Put,
        S3Op::List,
        S3Op::Delete,
        S3Op::Head,
    ]
    .map(|op| m.count(op));
    run(&dynamic, &plain()).expect("built");
    let after = [
        S3Op::Get,
        S3Op::GetRange,
        S3Op::Put,
        S3Op::List,
        S3Op::Delete,
        S3Op::Head,
    ]
    .map(|op| m.count(op));
    let delta: Vec<u64> = after.iter().zip(before).map(|(a, b)| a - b).collect();
    assert_eq!(
        delta[0] + delta[1],
        1 + blobs.len() as u64 + 2,
        "the parent's register, a GET a blob, and each half's register before its publish"
    );
    assert_eq!(delta[2], 4, "a segment blob and a register create a half");
    assert_eq!(delta[3], 0, "no LIST");
    assert_eq!(delta[4], 0, "no DELETE");
    assert_eq!(delta[5], 0, "no HEAD");
}

#[test]
fn a_build_the_node_will_not_grant_memory_for_is_refused_before_it_writes() {
    let (st, dynamic) = emulator();
    let (_, writes, _) = parent_writes();
    publish_parent(&dynamic, plain(), &writes);
    let puts = st.meter().count(S3Op::Put);
    let reader = DirectoryReader::open(&restored(&dynamic, 0)).expect("open");
    let needed = reservation(reader.segment_readers().iter().map(|s| s.max_doc));
    assert!(needed > 0);
    let refused = run_gated(&dynamic, &plain(), &Gate(needed - 1));
    assert!(
        matches!(refused, Err(SplitError::Refused(b)) if b == needed),
        "{refused:?}"
    );
    assert_eq!(st.meter().count(S3Op::Put), puts, "nothing published");
    run_gated(&dynamic, &plain(), &Gate(needed)).expect("granted at the reservation");
}

#[test]
fn a_split_its_caller_declines_writes_nothing_and_was_told_each_half_s_documents() {
    let (st, dynamic) = emulator();
    let (_, writes, _) = parent_writes();
    publish_parent(&dynamic, plain(), &writes);
    let puts = st.meter().count(S3Op::Put);
    let mut told = None;
    let declined = run_admitted(&dynamic, &plain(), &Gate(u64::MAX), &mut |l, r| {
        told = Some((l, r));
        Err("no".to_owned())
    });
    assert!(
        matches!(&declined, Err(SplitError::Declined(why)) if why == "no"),
        "{declined:?}"
    );
    assert_eq!(st.meter().count(S3Op::Put), puts, "nothing published");
    let built = run_gated(&dynamic, &plain(), &Gate(u64::MAX)).expect("built");
    assert_eq!(told, Some((built.left.docs, built.right.docs)));
    assert!(built.left.docs > 0 && built.right.docs > 0);
}

/// docs/specs/metadata-on-state/SPEC.md AC-17: a split restores its source
/// from the register store it is given, not the object store's registers.
#[test]
fn a_split_restores_its_source_from_the_register_store_it_is_given() {
    use oss_blob::state::{MemState, StateStore};
    use oss_writer::index::knn::WriterFormat;
    let st = store();
    let (_, writes, _) = parent_writes();
    publish_parent(&st, plain(), &writes);
    // The parent's commit moves into another register store.
    let key = unit(0).manifest_key("").expect("key");
    let mut buf = vec![0u8; 1 << 20];
    let read = st
        .read_register(&key, &mut buf)
        .expect("reads")
        .expect("held");
    let state = MemState::new(1 << 24);
    state.create(&key, &buf[..read.len]).expect("moved");
    assert!(st.delete_register(&key, read.generation).expect("deleted"));
    let (layout, split) = plan();
    let scratch = TempDir::new("split-held");
    let built = oss_writer::split::build_with_format(
        (&st, &state),
        "",
        INDEX,
        &layout,
        split,
        (&plain(), WriterFormat::default()),
        scratch.path(),
        &mut vec![0u8; 1 << 16],
        &Gate(u64::MAX),
        100,
        &mut |_, _| Ok(()),
    );
    assert!(built.is_ok(), "{built:?}");
    // Over the object store's registers alone there is nothing to split.
    assert!(matches!(
        run(&st, &plain()),
        Err(SplitError::NothingPublished(0))
    ));
}
