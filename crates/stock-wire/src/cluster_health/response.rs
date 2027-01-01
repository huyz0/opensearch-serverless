//! `ClusterHealthResponse` with its `ClusterStateHealth`,
//! `ClusterIndexHealth` and `ClusterShardHealth`. A Rust manager never
//! answers an awareness-attributes level, so the awareness health is
//! written absent and refused when read.

use oss_transport::stream::{Input, Output};

use super::MAX_ENTRIES;
use crate::Error;
use crate::common::TimeValue;
use crate::generic::{read_double, write_double};

const WHAT: &str = "a cluster health response";

/// The copy counts of one shard.
#[derive(Debug, Clone, PartialEq)]
pub struct ShardHealth {
    /// The shard's number.
    pub shard: i32,
    /// `ClusterHealthStatus.value()`.
    pub status: u8,
    /// Copies started.
    pub active: i32,
    /// Copies relocating.
    pub relocating: i32,
    /// Copies initializing.
    pub initializing: i32,
    /// Copies unassigned.
    pub unassigned: i32,
    /// Whether the primary is active.
    pub primary_active: bool,
}

/// The health of one index; `shards` is empty below the shards level.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexHealth {
    /// The index name.
    pub index: String,
    /// `index.number_of_shards`.
    pub number_of_shards: i32,
    /// `index.number_of_replicas`.
    pub number_of_replicas: i32,
    /// Primaries started.
    pub active_primaries: i32,
    /// Copies started.
    pub active: i32,
    /// Copies relocating.
    pub relocating: i32,
    /// Copies initializing.
    pub initializing: i32,
    /// Copies unassigned.
    pub unassigned: i32,
    /// `ClusterHealthStatus.value()`.
    pub status: u8,
    /// Each shard's health.
    pub shards: Vec<ShardHealth>,
}

/// `ClusterStateHealth`; `indices` is empty at the cluster level.
#[derive(Debug, Clone, PartialEq)]
pub struct StateHealth {
    /// Primaries started.
    pub active_primaries: i32,
    /// Copies started.
    pub active: i32,
    /// Copies relocating.
    pub relocating: i32,
    /// Copies initializing.
    pub initializing: i32,
    /// Copies unassigned.
    pub unassigned: i32,
    /// Nodes in the state.
    pub nodes: i32,
    /// Data nodes in the state.
    pub data_nodes: i32,
    /// Whether the state names a manager.
    pub has_cluster_manager: bool,
    /// `ClusterHealthStatus.value()`.
    pub status: u8,
    /// Each index's health.
    pub indices: Vec<IndexHealth>,
    /// The share of copies started, in percent.
    pub active_shards_percent: f64,
}

/// `cluster:monitor/health`'s answer.
#[derive(Debug, Clone, PartialEq)]
pub struct ClusterHealthResponse {
    /// The cluster's name.
    pub cluster_name: String,
    /// `ClusterHealthStatus.value()` of the answer.
    pub status: u8,
    /// The state's health.
    pub state: StateHealth,
    /// Tasks waiting in the manager's queue.
    pub pending_tasks: i32,
    /// Whether a wait ran out.
    pub timed_out: bool,
    /// Shard data fetches in flight.
    pub in_flight_fetch: i32,
    /// Unassigned copies whose allocation is delayed.
    pub delayed_unassigned: i32,
    /// How long the oldest pending task has waited.
    pub task_max_waiting: TimeValue,
}

impl ClusterHealthResponse {
    /// `ClusterHealthResponse.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.string(&self.cluster_name)?;
        out.byte(self.status)?;
        self.state.write(out)?;
        out.int(self.pending_tasks)?;
        out.bool(self.timed_out)?;
        out.int(self.in_flight_fetch)?;
        out.int(self.delayed_unassigned)?;
        self.task_max_waiting.write(out)?;
        // No `ClusterAwarenessHealth`.
        out.bool(false)?;
        Ok(())
    }

    /// `ClusterHealthResponse(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; an awareness health, which is not read; bytes
    /// left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let cluster_name = input.string(WHAT)?;
        let status = input.byte(WHAT)?;
        let state = StateHealth::read(input)?;
        let pending_tasks = input.int(WHAT)?;
        let timed_out = input.bool(WHAT)?;
        let in_flight_fetch = input.int(WHAT)?;
        let delayed_unassigned = input.int(WHAT)?;
        let task_max_waiting = TimeValue::read(input)?;
        if input.bool(WHAT)? {
            return Err(Error::unsupported(WHAT, "an awareness attributes health"));
        }
        input.finish(WHAT)?;
        Ok(Self {
            cluster_name,
            status,
            state,
            pending_tasks,
            timed_out,
            in_flight_fetch,
            delayed_unassigned,
            task_max_waiting,
        })
    }
}

impl StateHealth {
    fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        for count in [
            self.active_primaries,
            self.active,
            self.relocating,
            self.initializing,
            self.unassigned,
            self.nodes,
            self.data_nodes,
        ] {
            out.vint(count)?;
        }
        out.bool(self.has_cluster_manager)?;
        out.byte(self.status)?;
        out.count(self.indices.len())?;
        for index in &self.indices {
            index.write(out)?;
        }
        write_double(out, self.active_shards_percent)
    }

    fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let mut counts = [0; 7];
        for count in &mut counts {
            *count = input.vint(WHAT)?;
        }
        let [
            active_primaries,
            active,
            relocating,
            initializing,
            unassigned,
            nodes,
            data_nodes,
        ] = counts;
        let has_cluster_manager = input.bool(WHAT)?;
        let status = input.byte(WHAT)?;
        // An index takes at least its name's length and ten bytes of counts.
        let count = bounded(input, 11)?;
        // ALLOC: at most MAX_ENTRIES indices, read from a bounded frame.
        let mut indices = Vec::with_capacity(count);
        for _ in 0..count {
            indices.push(IndexHealth::read(input)?);
        }
        Ok(Self {
            active_primaries,
            active,
            relocating,
            initializing,
            unassigned,
            nodes,
            data_nodes,
            has_cluster_manager,
            status,
            indices,
            active_shards_percent: read_double(input)?,
        })
    }
}

impl IndexHealth {
    fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.string(&self.index)?;
        for count in [
            self.number_of_shards,
            self.number_of_replicas,
            self.active_primaries,
            self.active,
            self.relocating,
            self.initializing,
            self.unassigned,
        ] {
            out.vint(count)?;
        }
        out.byte(self.status)?;
        out.count(self.shards.len())?;
        for shard in &self.shards {
            shard.write(out)?;
        }
        Ok(())
    }

    fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let index = input.string(WHAT)?;
        let mut counts = [0; 7];
        for count in &mut counts {
            *count = input.vint(WHAT)?;
        }
        let [
            number_of_shards,
            number_of_replicas,
            active_primaries,
            active,
            relocating,
            initializing,
            unassigned,
        ] = counts;
        let status = input.byte(WHAT)?;
        // A shard takes at least seven bytes.
        let count = bounded(input, 7)?;
        // ALLOC: at most MAX_ENTRIES shards, read from a bounded frame.
        let mut shards = Vec::with_capacity(count);
        for _ in 0..count {
            shards.push(ShardHealth::read(input)?);
        }
        Ok(Self {
            index,
            number_of_shards,
            number_of_replicas,
            active_primaries,
            active,
            relocating,
            initializing,
            unassigned,
            status,
            shards,
        })
    }
}

impl ShardHealth {
    fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.vint(self.shard)?;
        out.byte(self.status)?;
        for count in [
            self.active,
            self.relocating,
            self.initializing,
            self.unassigned,
        ] {
            out.vint(count)?;
        }
        out.bool(self.primary_active)?;
        Ok(())
    }

    fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let shard = input.vint(WHAT)?;
        let status = input.byte(WHAT)?;
        let mut counts = [0; 4];
        for count in &mut counts {
            *count = input.vint(WHAT)?;
        }
        let [active, relocating, initializing, unassigned] = counts;
        Ok(Self {
            shard,
            status,
            active,
            relocating,
            initializing,
            unassigned,
            primary_active: input.bool(WHAT)?,
        })
    }
}

fn bounded(input: &mut Input<'_>, min_each: usize) -> Result<usize, Error> {
    let count = input.count(min_each, WHAT)?;
    if count > MAX_ENTRIES {
        return Err(Error::malformed(WHAT, "more entries than the bound"));
    }
    Ok(count)
}
