//! `ClusterHealthResponse.toXContent`, field for field.

use super::super::java_order::order;
use super::super::json;
use super::compute::{IndexHealth, Level, StateHealth, Status};

/// What a rendered health carries beyond the computed health.
pub(crate) struct Answer<'a> {
    pub(crate) cluster: &'a str,
    pub(crate) health: &'a StateHealth,
    /// The status after the request's checks (a missing index turns it red).
    pub(crate) status: Status,
    pub(crate) timed_out: bool,
    pub(crate) level: Level,
    pub(crate) human: bool,
}

fn index(out: &mut Vec<u8>, index: &IndexHealth, level: Level) {
    json::key(out, &index.name);
    out.push(b'{');
    json::text(out, "status", index.status.name());
    json::int(out, "number_of_shards", index.shards_wanted);
    json::int(out, "number_of_replicas", index.replicas_wanted);
    json::int(out, "active_primary_shards", index.counts.active_primary);
    json::int(out, "active_shards", index.counts.active);
    json::int(out, "relocating_shards", index.counts.relocating);
    json::int(out, "initializing_shards", index.counts.initializing);
    json::int(out, "unassigned_shards", index.counts.unassigned);
    if level == Level::Shards {
        json::key(out, "shards");
        out.push(b'{');
        for shard in &index.shards {
            json::key(out, &shard.id.to_string());
            out.push(b'{');
            json::text(out, "status", shard.status.name());
            json::boolean(out, "primary_active", shard.primary_active);
            json::int(out, "active_shards", shard.counts.active);
            json::int(out, "relocating_shards", shard.counts.relocating);
            json::int(out, "initializing_shards", shard.counts.initializing);
            json::int(out, "unassigned_shards", shard.counts.unassigned);
            out.push(b'}');
        }
        out.push(b'}');
    }
    out.push(b'}');
}

/// The response body. A member's own manager service never queues a task
/// and never fetches shard data, so pending tasks, in-flight fetches and
/// the longest wait are zero, as on any Java node that is not the manager.
pub(crate) fn render(answer: &Answer<'_>) -> Vec<u8> {
    let h = answer.health;
    // ALLOC: the body, bounded by the indices and shards reported.
    let mut out = Vec::with_capacity(512);
    out.push(b'{');
    json::text(&mut out, "cluster_name", answer.cluster);
    json::text(&mut out, "status", answer.status.name());
    json::boolean(&mut out, "timed_out", answer.timed_out);
    json::int(&mut out, "number_of_nodes", h.nodes);
    json::int(&mut out, "number_of_data_nodes", h.data_nodes);
    json::boolean(&mut out, "discovered_master", h.has_manager);
    json::boolean(&mut out, "discovered_cluster_manager", h.has_manager);
    json::int(&mut out, "active_primary_shards", h.counts.active_primary);
    json::int(&mut out, "active_shards", h.counts.active);
    json::int(&mut out, "relocating_shards", h.counts.relocating);
    json::int(&mut out, "initializing_shards", h.counts.initializing);
    json::int(&mut out, "unassigned_shards", h.counts.unassigned);
    json::int(
        &mut out,
        "delayed_unassigned_shards",
        h.counts.delayed_unassigned,
    );
    json::int(&mut out, "number_of_pending_tasks", 0);
    json::int(&mut out, "number_of_in_flight_fetch", 0);
    if answer.human {
        json::text(&mut out, "task_max_waiting_in_queue", "0s");
    }
    json::int(&mut out, "task_max_waiting_in_queue_millis", 0);
    if answer.human {
        json::text(
            &mut out,
            "active_shards_percent",
            &json::percent(h.active_percent),
        );
    }
    json::raw(
        &mut out,
        "active_shards_percent_as_number",
        &json::double(h.active_percent),
    );
    if answer.level != Level::Cluster {
        json::key(&mut out, "indices");
        out.push(b'{');
        // `ClusterStateHealth` keeps its indices in a `HashMap`.
        let names: Vec<&str> = h.indices.iter().map(|i| i.name.as_str()).collect();
        for at in order(&names) {
            index(&mut out, &h.indices[at], answer.level);
        }
        out.push(b'}');
    }
    out.push(b'}');
    out
}
