//! The index the role tests write to.

use oss_writer::bulk::IndexInfo;

/// An index called `name` of `shards` shards, with every option unset.
pub(crate) fn info(name: &str, shards: u32) -> IndexInfo {
    IndexInfo {
        name: name.into(),
        uuid: format!("{name}-uuid"),
        shards,
        layout: None,
        partition_size: 1,
        routing_shards: shards,
        routing_required: false,
        write_block: Default::default(),
        read_block: false,
        split_max_bytes: None,
        default_pipeline: None,
        final_pipeline: None,
        merge: Default::default(),
    }
}
