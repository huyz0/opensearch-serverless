//! Project the durable capture state into the stock snapshot status envelope.

use std::collections::BTreeMap;
use std::io::{self, Write};

use oss_coordinator::indices::{byte_value::ByteValue, time_value::TimeValue};
use oss_format::visit_snapshot_file_totals;
use oss_meta::SnapshotStatusRecord;
use oss_rest::RestError;
use serde::Serialize;

use crate::route_util::refuse;

/// Status output is bounded independently of the snapshot record size.
const MAX_SHARDS: usize = 4096;
const MAX_INDICES: usize = 1024;
const MAX_RESPONSE_BYTES: usize = 4 << 20;
const RESPONSE_TAIL_BYTES: usize = 2;

/// Response scratch includes the bounded serialization and the current record's model.
pub(super) const SCRATCH_BYTES: usize = 12 << 20;

#[derive(Default, Serialize)]
struct Totals {
    file_count: u64,
    size_in_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<String>,
}

impl Totals {
    fn add(&mut self, other: &Self) {
        self.file_count = self.file_count.saturating_add(other.file_count);
        self.size_in_bytes = self.size_in_bytes.saturating_add(other.size_in_bytes);
    }
}

#[derive(Default, Serialize)]
struct Stats {
    incremental: Totals,
    total: Totals,
    start_time_in_millis: i64,
    time_in_millis: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    time: Option<String>,
}

impl Stats {
    fn humanize(&mut self) {
        // ALLOC: at most three short display strings per bounded shard, index or snapshot.
        self.incremental.size = Some(ByteValue::from_bytes(self.incremental.size_in_bytes).human());
        self.total.size = Some(ByteValue::from_bytes(self.total.size_in_bytes).human());
        self.time = Some(TimeValue::from_millis(self.time_in_millis).human());
    }
}

#[derive(Clone, Copy, Default, Serialize)]
struct ShardCounts {
    initializing: u32,
    started: u32,
    finalizing: u32,
    done: u32,
    failed: u32,
    total: u32,
}

impl ShardCounts {
    fn observe(&mut self, stage: Stage) {
        match stage {
            Stage::Started => self.started = self.started.saturating_add(1),
            Stage::Done => self.done = self.done.saturating_add(1),
            Stage::Failure => self.failed = self.failed.saturating_add(1),
        }
        self.total = self.total.saturating_add(1);
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "UPPERCASE")]
enum Stage {
    Started,
    Done,
    Failure,
}

#[derive(Serialize)]
struct ShardStatus {
    stage: Stage,
    stats: Stats,
}

#[derive(Default, Serialize)]
struct IndexStatus {
    shards_stats: ShardCounts,
    stats: Stats,
    #[serde(serialize_with = "shard_map")]
    shards: Vec<ShardStatus>,
}

#[derive(Serialize)]
struct SnapshotStatus<'a> {
    snapshot: &'a str,
    repository: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    uuid: Option<&'a str>,
    state: &'static str,
    include_global_state: bool,
    shards_stats: ShardCounts,
    stats: Stats,
    indices: BTreeMap<&'a str, IndexStatus>,
}

// A shard identifier is a key in the stock object, while the local model keeps
// dense slots so applying file counts to a shard is constant time.
fn shard_map<S: serde::Serializer>(
    shards: &[ShardStatus],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeMap;

    let mut map = serializer.serialize_map(Some(shards.len()))?;
    for (shard, value) in shards.iter().enumerate() {
        map.serialize_entry(&shard, value)?;
    }
    map.end()
}

fn too_large() -> RestError {
    refuse(
        429,
        "circuit_breaking_exception",
        "snapshot status exceeds the node's response limit",
    )
}

struct LimitedResponse<'a>(&'a mut Vec<u8>);

impl Write for LimitedResponse<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self
            .0
            .len()
            .saturating_add(bytes.len())
            .saturating_add(RESPONSE_TAIL_BYTES)
            > MAX_RESPONSE_BYTES
        {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        // ALLOC: geometric buffer growth of a MAX_RESPONSE_BYTES answer, reserved by the route.
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) struct Answer {
    json: Vec<u8>,
    indices: usize,
    shards: usize,
    populated: bool,
    human: bool,
}

impl Answer {
    pub(super) fn new(human: bool) -> Self {
        // ALLOC: one response buffer up to MAX_RESPONSE_BYTES, reserved by the caller.
        Self {
            json: br#"{"snapshots":["#.to_vec(),
            indices: 0,
            shards: 0,
            populated: false,
            human,
        }
    }

    pub(super) fn push(
        &mut self,
        record: SnapshotStatusRecord<'_>,
        selected: &[&str],
        now: i64,
    ) -> Result<(), RestError> {
        let summary = &record.summary;
        let includes = |name: &str| selected.is_empty() || selected.contains(&name);
        let mut status = SnapshotStatus {
            snapshot: &summary.name,
            repository: &summary.repo,
            uuid: summary.uuid.as_deref(),
            state: state(&record),
            include_global_state: summary.has_global_state,
            shards_stats: ShardCounts::default(),
            stats: Stats {
                start_time_in_millis: summary.start_millis,
                time_in_millis: if record.finished {
                    summary.end_millis
                } else {
                    now
                }
                .saturating_sub(summary.start_millis)
                .max(0),
                ..Stats::default()
            },
            // ALLOC: at most MAX_INDICES records, with at most MAX_SHARDS slots (reserved).
            indices: BTreeMap::new(),
        };
        // Allow space for the escaped names and the fixed fields of each selected shard.
        let mut upper = 512usize
            .saturating_add(summary.name.len().saturating_mul(6))
            .saturating_add(summary.repo.len().saturating_mul(6))
            .saturating_add(
                summary
                    .uuid
                    .as_ref()
                    .map_or(0, |uuid| uuid.len().saturating_mul(6)),
            );
        if self.json.len().saturating_add(upper) > MAX_RESPONSE_BYTES {
            return Err(too_large());
        }
        for index in summary.indices.iter().filter(|index| includes(&index.name)) {
            let n = usize::try_from(index.shards).map_err(|_| too_large())?;
            self.indices = self.indices.saturating_add(1);
            self.shards = self.shards.saturating_add(n);
            upper = upper
                .saturating_add(512)
                .saturating_add(index.name.len().saturating_mul(6))
                .saturating_add(n.saturating_mul(384));
            if self.indices > MAX_INDICES
                || self.shards > MAX_SHARDS
                || self.json.len().saturating_add(upper) > MAX_RESPONSE_BYTES
            {
                return Err(too_large());
            }
            // ALLOC: one slot a requested shard, covered by MAX_SHARDS and the caller's reservation.
            let mut shards = Vec::with_capacity(n);
            shards.resize_with(n, || ShardStatus {
                stage: Stage::Started,
                stats: Stats::default(),
            });
            for failed in &index.failed_shards {
                if let Some(shard) = shards.get_mut(*failed as usize) {
                    shard.stage = Stage::Failure;
                }
            }
            status.indices.insert(
                &index.name,
                IndexStatus {
                    shards,
                    ..IndexStatus::default()
                },
            );
        }
        visit_snapshot_file_totals(record.record, includes, |name, number, files, bytes| {
            if let Some(shard) = status
                .indices
                .get_mut(name)
                .and_then(|index| index.shards.get_mut(number as usize))
            {
                shard.stage = Stage::Done;
                shard.stats.total = Totals {
                    file_count: files,
                    size_in_bytes: bytes,
                    size: None,
                };
            }
        })
        .map_err(|error| refuse(500, "snapshot_unreadable", error.to_string()))?;
        for index in status.indices.values_mut() {
            for shard in &mut index.shards {
                if record.finished && matches!(shard.stage, Stage::Started) {
                    shard.stage = Stage::Failure;
                }
                index.shards_stats.observe(shard.stage);
                status.shards_stats.observe(shard.stage);
                index.stats.total.add(&shard.stats.total);
                status.stats.total.add(&shard.stats.total);
                if self.human {
                    shard.stats.humanize();
                }
            }
            if self.human {
                index.stats.humanize();
            }
        }
        if self.human {
            status.stats.humanize();
        }
        if self.populated {
            self.json.push(b',');
        }
        // ALLOC: once for the current projection, with its upper size checked above.
        serde_json::to_writer(LimitedResponse(&mut self.json), &status).map_err(|error| {
            if error.io_error_kind() == Some(io::ErrorKind::FileTooLarge) {
                too_large()
            } else {
                refuse(500, "snapshot_unreadable", error.to_string())
            }
        })?;
        self.populated = true;
        Ok(())
    }

    pub(super) fn finish(mut self) -> Vec<u8> {
        self.json.extend_from_slice(b"]}");
        self.json
    }
}

pub(in crate::snapshot_route) fn state(record: &SnapshotStatusRecord<'_>) -> &'static str {
    if !record.finished {
        "STARTED"
    } else if record
        .summary
        .indices
        .iter()
        .any(|index| index.capturing() || !index.failed_shards.is_empty())
    {
        if record
            .summary
            .indices
            .iter()
            .any(|index| index.captured > 0)
        {
            "PARTIAL"
        } else {
            "FAILED"
        }
    } else {
        "SUCCESS"
    }
}
