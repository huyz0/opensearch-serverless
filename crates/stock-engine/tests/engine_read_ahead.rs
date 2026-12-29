//! docs/specs/stock-write-path AC-3: a stock shard indexes a source read
//! ahead of it as it indexes one it reads itself, translog included.

use std::sync::Arc;

use lucene_store::ByteBuffersDirectory;
use oss_doc::mapping::Mapping;
use oss_shard_engine::Expect;
use oss_stock_engine::engine::{LocalShard, Schema};
use oss_stock_engine::translog::{MemDisk, TranslogDisk};

fn create<'d>(dir: &'d ByteBuffersDirectory, disk: &Arc<MemDisk>) -> LocalShard<'d> {
    let disk: Arc<dyn TranslogDisk> = disk.clone();
    let mapping = Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping");
    LocalShard::create(dir, disk, Schema::new(Arc::new(mapping)), 1, Box::new(|| 0))
        .expect("creates")
}

fn ops(s: &mut LocalShard<'_>) -> Vec<(i64, i64)> {
    let mut ops = s.translog_snapshot(0, i64::MAX).expect("snapshot");
    let mut out = Vec::new();
    while let Some(op) = ops.next().expect("next") {
        out.push((op.seq_no(), op.primary_term()));
    }
    out.sort_unstable();
    out
}

#[test]
fn a_source_read_ahead_is_indexed_and_logged_as_one_read_in_place() {
    let (d1, m1) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let (d2, m2) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let (mut ahead, mut here) = (create(&d1, &m1), create(&d2, &m2));
    for s in [&mut ahead, &mut here] {
        s.index("a", br#"{"n":1}"#, None, false, &Expect::default())
            .expect("a");
    }
    let plan = ahead.fast_plan().expect("a plan");
    let src = br#"{"n":2}"#;
    let read = LocalShard::read_ahead(&plan, "b", src, None);
    assert!(read.is_some(), "the plan reads it");
    assert!(LocalShard::read_ahead(&plan, "b", src, Some("r")).is_none());
    let a = ahead
        .index_read("b", src, None, false, &Expect::default(), read)
        .expect("read ahead");
    let h = here
        .index("b", src, None, false, &Expect::default())
        .expect("read in place");
    assert_eq!(a, h);
    assert_eq!(ops(&mut ahead), ops(&mut here));
    let got = ahead.get("b", true).expect("get").expect("live");
    assert_eq!(got.source, src);
}
