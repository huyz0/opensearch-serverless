//! docs/specs/unit-split-build: how the halves are published and fenced.

use super::*;

#[test]
fn a_half_is_published_at_term_one_with_no_writer_and_its_first_writer_publishes_over_it() {
    let st = store();
    publish_parent(&st, plain(), &[Write::Index("a", None, r#"{"n":1}"#)]);
    let before = manifest_of(&st, 0).1;
    let built = run(&st, &plain()).expect("built");
    assert_eq!(
        manifest_of(&st, 0).1,
        before,
        "the parent's register is untouched"
    );
    let (bytes, _) = manifest_of(&st, built.left.unit);
    let manifest = CommitManifest::parse(&bytes).expect("manifest");
    assert_eq!(manifest.term, 1);
    assert_eq!(manifest.writer, None);
    let dir = restored(&st, built.left.unit);
    let mut s = shard(&dir, plain(), 1);
    s.index("b", br#"{"n":1}"#, false, &Expect::default())
        .expect("indexed");
    s.refresh().expect("refresh");
    let files = s.committed_files().expect("files");
    let mut writer = ShardPublisher::new(Arc::clone(&st), "", &unit(built.left.unit)).expect("p");
    writer
        .publish(&dir, &files, 1, "node-1", 0, 200)
        .expect("the first writer publishes over the half");
    let mut again = ShardPublisher::new(Arc::clone(&st), "", &unit(built.left.unit)).expect("p");
    let refused = again.publish_unowned(&dir, &files, 1, 300);
    assert!(
        matches!(refused, Err(PublishError::Foreign { .. })),
        "{refused:?}"
    );
}

/// A register whose first swap loses to another unowned commit swapped in
/// just before it, as a second build of the same half racing this one.
struct Raced {
    store: Arc<dyn BlobStore>,
    key: String,
    raced: std::sync::atomic::AtomicBool,
}

impl CommitRegister for Raced {
    fn read(&self) -> Result<Option<RegisterValue>, PublishError> {
        let mut buf = vec![0u8; 1 << 20];
        Ok(self
            .store
            .read_register(&self.key, &mut buf)
            .expect("reads")
            .map(|r| {
                buf.truncate(r.len);
                RegisterValue {
                    generation: r.generation,
                    bytes: buf,
                }
            }))
    }

    fn swap(&self, expected: u64, value: &[u8]) -> Result<SwapOutcome, PublishError> {
        if !self.raced.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let other = oss_format::encode_manifest(1, None, &[], -1, -1).expect("manifest");
            self.store
                .swap_register(&self.key, expected, &other)
                .expect("the other build lands");
        }
        Ok(self
            .store
            .swap_register(&self.key, expected, value)
            .expect("swaps"))
    }
}

#[test]
fn an_unowned_publish_that_loses_to_another_unowned_one_is_stale() {
    let st = store();
    publish_parent(&st, plain(), &[Write::Index("a", None, r#"{"n":1}"#)]);
    let dir = restored(&st, 0);
    let files = segment_infos::read_latest(&dir).expect("infos");
    let files =
        lucene_index::index_file_deleter::files_of_infos(&dir, &files, true).expect("files");
    let mut p = ShardPublisher::new(Arc::clone(&st), "", &unit(7)).expect("publisher");
    p.commit_register(Arc::new(Raced {
        store: Arc::clone(&st),
        key: unit(7).manifest_key("").expect("key"),
        raced: std::sync::atomic::AtomicBool::new(false),
    }));
    let lost = p.publish_unowned(&dir, &files, 1, 5);
    assert!(
        matches!(
            lost,
            Err(PublishError::Stale {
                term: 1,
                found: Some(1)
            })
        ),
        "{lost:?}"
    );
}
