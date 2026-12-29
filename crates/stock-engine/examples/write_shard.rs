//! Writes `tests/fixtures/engine/ops.json` into a new stock shard directory
//! as the recording did, flush included, and stops without a last flush, so
//! the directory's newest commit is the one the flush made. `record.py
//! rust` runs this and dumps the result with Java's `ShardDump`.
//!
//!   cargo run -p oss-stock-engine --example write_shard -- <out dir>

#[path = "../tests/engine_ops/mod.rs"]
mod engine_ops;

use oss_stock_engine::engine::Schema;
use std::sync::Arc;

use lucene_store::FsDirectory;
use oss_doc::mapping::Mapping;
use oss_stock_engine::engine::LocalShard;
use oss_stock_engine::translog::{FsDisk, TranslogDisk};

fn main() {
    let out = std::path::PathBuf::from(std::env::args().nth(1).expect("an output directory"));
    std::fs::create_dir_all(out.join("index")).expect("makes the index directory");
    std::fs::create_dir_all(out.join("translog")).expect("makes the translog directory");
    let mapping =
        Arc::new(Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping"));
    let dir = FsDirectory::open(out.join("index"));
    let disk: Arc<dyn TranslogDisk> =
        Arc::new(FsDisk::new(out.join("translog")).expect("translog disk"));
    let mut shard =
        LocalShard::create(&dir, disk, Schema::new(mapping), 1, Box::new(|| 0)).expect("creates");
    engine_ops::run(&mut shard, &engine_ops::read_json("ops.json"));
}
