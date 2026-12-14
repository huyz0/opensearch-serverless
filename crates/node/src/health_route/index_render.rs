//! One index's part of a `GET /_cluster/health` answer.

use std::io::Write;

use oss_coordinator::cluster::health::{IndexHealth, ShardState, Status};
use oss_rest::RestError;

/// Writes `each`, with `"storage_mode":"ebs"` for an index on node disks
/// (docs/specs/ebs-health) and each shard when `per_shard`.
pub(super) fn index(
    out: &mut Vec<u8>,
    each: &IndexHealth,
    on_disks: bool,
    per_shard: bool,
) -> Result<(), RestError> {
    write!(
        out,
        "{{\"status\":\"{}\",\"number_of_shards\":{},\"number_of_replicas\":0,\"active_primary_shards\":{a},\
         \"active_shards\":{a},\"relocating_shards\":0,\"initializing_shards\":0,\"unassigned_shards\":{},\
         \"dormant_shards\":{}",
        each.status.as_str(),
        each.counts.shards,
        each.counts.unservable.saturating_add(each.counts.short),
        each.counts.dormant,
        a = each.counts.active,
    )?;
    if on_disks {
        out.write_all(b",\"storage_mode\":\"ebs\"")?;
    }
    if per_shard {
        out.write_all(b",\"shards\":{")?;
        for (i, (shard, state)) in each.per_shard.iter().enumerate() {
            if i > 0 {
                out.write_all(b",")?;
            }
            let (colour, word) = match state {
                ShardState::Owned => (Status::Green, "owned"),
                ShardState::Dormant => (Status::Green, "dormant"),
                ShardState::Unservable => (Status::Red, "unservable"),
            };
            write!(
                out,
                "\"{shard}\":{{\"status\":\"{}\",\"state\":\"{word}\",\"number_of_replicas\":0}}",
                colour.as_str()
            )?;
        }
        out.write_all(b"}")?;
    }
    out.write_all(b"}")?;
    Ok(())
}
