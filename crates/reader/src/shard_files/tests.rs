//! The register limit, an empty commit, and pinned mappings.

// Tests; compiled only under `#[cfg(test)]` from the parent module.
#![cfg(test)]

use oss_blob::{Emulator, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool};

use super::*;

fn store_with(key: &str, len: usize) -> PooledStore<Emulator> {
    let config = BudgetConfig::new(1 << 20)
        .with_pool(Pool::Transport, 1 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, 16, 1).expect("fits");
    let store = PooledStore::new(Emulator::new(1 << 20, 1), buffers);
    store
        .put(key, &mut SliceSource::new(&vec![7u8; len]))
        .expect("put");
    store
}

#[test]
fn a_register_at_its_limit_is_read_and_one_byte_more_is_refused() {
    let store = store_with("r", 100);
    assert_eq!(
        read_register(&store, "r", 100).expect("at the limit").len(),
        100
    );
    assert!(matches!(
        read_register(&store, "r", 99),
        Err(ReaderError::RegisterTooLarge)
    ));
    assert!(matches!(
        read_register(&store, "missing", 100),
        Err(ReaderError::Blob(oss_blob::BlobError::NotFound))
    ));
}

#[test]
fn a_register_held_elsewhere_is_read_whole_past_the_first_read_and_framed() {
    use oss_blob::state::{MemState, MeteredState, StateCounts, StateOp, StateStore};
    let mem = std::sync::Arc::new(MemState::new(1 << 20));
    let counts = std::sync::Arc::new(StateCounts::new("mem"));
    let state = std::sync::Arc::new(MeteredState::new(mem, std::sync::Arc::clone(&counts)));
    let value = vec![9u8; 70 << 10];
    state.create("r", &value).expect("create");
    state.create("small", b"tiny").expect("create");
    let store = store_with("other", 1).with_registers(state.clone());
    let max = 100 << 10;
    let reads = || counts.count(StateOp::Read);
    // A small register: one read, framed, exactly its length.
    let before = reads();
    let small = read_register(&store, "small", max).expect("read");
    assert_eq!(reads() - before, 1);
    assert_eq!((small.len(), small.capacity()), (12, 12));
    assert_eq!(Register::parse(&small).expect("framed").value, b"tiny");
    // Past the first read: one more read, and nothing more held than it.
    let before = reads();
    let bytes = read_register(&store, "r", max).expect("read");
    assert_eq!(reads() - before, 2);
    assert_eq!(bytes.capacity(), bytes.len());
    let register = Register::parse(&bytes).expect("framed");
    assert_eq!(register.value, &value[..]);
    let mut buf = vec![0u8; 80 << 10];
    let generation = state
        .read("r", &mut buf)
        .expect("read")
        .expect("held")
        .generation;
    assert_eq!(register.generation, generation);
    // The limit counts the generation, as on the object store.
    assert!(matches!(
        read_register(&store, "r", value.len() + 7),
        Err(ReaderError::RegisterTooLarge)
    ));
    assert_eq!(
        read_register(&store, "r", value.len() + 8)
            .expect("at the limit")
            .len(),
        value.len() + 8
    );
    assert!(matches!(
        read_register(&store, "missing", max),
        Err(ReaderError::Blob(oss_blob::BlobError::NotFound))
    ));
    // A key the store refuses is that error, not a register too large.
    assert!(matches!(
        read_register(&store, "", max),
        Err(ReaderError::Blob(oss_blob::BlobError::InvalidArgument(_)))
    ));
}

/// A register store whose every call fails.
struct Down;

impl oss_blob::state::StateStore for Down {
    fn read(&self, _: &str, _: &mut [u8]) -> oss_blob::BlobResult<Option<oss_blob::RegisterRead>> {
        Err(oss_blob::BlobError::Unavailable)
    }
    fn swap(&self, _: &str, _: u64, _: &[u8]) -> oss_blob::BlobResult<oss_blob::SwapOutcome> {
        Err(oss_blob::BlobError::Unavailable)
    }
    fn create(&self, _: &str, _: &[u8]) -> oss_blob::BlobResult<oss_blob::SwapOutcome> {
        Err(oss_blob::BlobError::Unavailable)
    }
    fn delete(&self, _: &str, _: u64) -> oss_blob::BlobResult<bool> {
        Err(oss_blob::BlobError::Unavailable)
    }
    // LIST: a test store that answers every call with a failure.
    fn list(
        &self,
        _: &str,
        _: Option<&str>,
        _: usize,
        _: &mut dyn FnMut(&str, u64),
    ) -> oss_blob::BlobResult<oss_blob::ListPage> {
        Err(oss_blob::BlobError::Unavailable)
    }
}

#[test]
fn a_failing_register_store_is_the_readers_error() {
    let store = store_with("other", 1).with_registers(std::sync::Arc::new(Down));
    assert!(matches!(
        read_register(&store, "r", 100),
        Err(ReaderError::Blob(oss_blob::BlobError::Unavailable))
    ));
}

#[test]
fn an_empty_commit_is_empty() {
    let files = ShardFiles::of(1, BTreeMap::new());
    assert!(files.is_empty());
    assert_eq!(files.len(), 0);
    let mut one = files.clone();
    one.files.insert(
        "segments_1".into(),
        FileRange {
            key: "k".into(),
            offset: 0,
            length: 1,
        },
    );
    assert!(!one.is_empty());
}

fn descriptor<'a>(mapping: &'a [u8], settings: &'a [u8]) -> IndexDescriptor<'a> {
    IndexDescriptor {
        name: "i".into(),
        uuid: "u".into(),
        number_of_shards: 1,
        bucket: None,
        has_unit_layout: false,
        unit_layout: None,
        mapping_escaped: Some(mapping),
        settings: Some(settings),
    }
}

// docs/specs/extension-analyzer AC-13
#[test]
fn an_index_that_pins_reads_its_mapping_with_the_pin_and_one_that_does_not_cannot() {
    let mapping = br#"{\"properties\":{\"t\":{\"type\":\"text\",\"analyzer\":\"ext_a\"}}}"#;
    let hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let pinned = format!(
        r#"{{"index.analysis.analyzer.ext_a.type":"serverless_module",
        "index.analysis.analyzer.ext_a.module":"{hash}",
        "index.analysis.analyzer.ext_a.version":"1",
        "index.analysis.analyzer.ext_a.limits.fuel":"500",
        "index.analysis.analyzer.ext_a.limits.memory_bytes":"1048576",
        "index.analysis.analyzer.ext_a.limits.deadline_ms":"50"}}"#
    );
    let meta = meta_of(&descriptor(mapping, pinned.as_bytes())).expect("reads");
    let field = meta.mapping.get("t").expect("field");
    assert_eq!(field.analyzer.as_deref(), Some("ext_a"));
    let plain = meta_of(&descriptor(mapping, b"{}")).expect("reads");
    assert!(matches!(
        plain.mapping.get("t").expect("field").ty,
        crate::mapping::FieldType::Unsupported(_)
    ));
}
