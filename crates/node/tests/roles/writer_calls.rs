//! One-document bulk writes to a writer role, as the takeover tests send
//! them, and the sequence number a write answered.

use std::time::Duration;

use oss_node::writer::{RoleTarget, WriterRole};
use oss_writer::bulk::{Bulk, BulkBudget, Defaults, IdGenerator, ItemResult, StreamConfig, stream};

pub(crate) fn write(role: &WriterRole, id: &str) -> ItemResult {
    write_to(role, "logs", id)
}

/// [`write`] into index `index`.
pub(crate) fn write_to(role: &WriterRole, index: &str, id: &str) -> ItemResult {
    write_source(role, index, id, r#"{"n":1}"#)
}

/// [`write_to`] with the document `source`.
pub(crate) fn write_source(role: &WriterRole, index: &str, id: &str, source: &str) -> ItemResult {
    let defaults = Defaults {
        index: Some(index.into()),
        ..Defaults::default()
    };
    let budget = BulkBudget::new(1 << 20, 2);
    let config = StreamConfig {
        slice_bytes: 1 << 20,
        max_wait: Duration::from_secs(5),
    };
    let mut target = RoleTarget::new(role);
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut buffer = [0u8; 4096];
    let mut run = Bulk::new(&mut target, &mut ids, 1, false);
    let body = format!("{{\"index\":{{\"_id\":\"{id}\"}}}}\n{source}\n");
    stream(
        &mut body.as_bytes(),
        &mut buffer,
        &defaults,
        &budget,
        config,
        &mut run,
    )
    .expect("streams");
    run.finish().expect("finishes").remove(0).result
}

pub(crate) fn seq(result: &ItemResult) -> i64 {
    match result {
        ItemResult::Written { written, .. } => written.seq_no,
        other => panic!("{other:?}"),
    }
}
