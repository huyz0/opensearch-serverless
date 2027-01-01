//! `ClusterHealthRequest` and its parents `ClusterManagerNodeReadRequest`
//! and `ClusterManagerNodeRequest`.

use oss_transport::stream::{Input, Output, TaskId};

use crate::Error;
use crate::common::TimeValue;
use crate::search::context::IndicesOptions;

/// `cluster:monitor/health`'s request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterHealthRequest {
    /// The request's parent task.
    pub parent: TaskId,
    /// How long the request may wait for a manager.
    pub cluster_manager_timeout: TimeValue,
    /// Whether the receiving node answers from its own state.
    pub local: bool,
    /// The indices, by name or expression; none is every index.
    pub indices: Vec<String>,
    /// How long the waits may take.
    pub timeout: TimeValue,
    /// `ClusterHealthStatus.value()` to wait for, if any.
    pub wait_for_status: Option<u8>,
    /// Wait until no shard relocates.
    pub wait_for_no_relocating_shards: bool,
    /// `ActiveShardCount`: -2 default, -1 all, else a count.
    pub wait_for_active_shards: i32,
    /// `wait_for_nodes`, as written (`>=3`, `le(2)`, `3`, or empty).
    pub wait_for_nodes: String,
    /// `Priority.value()` of the events to wait for, if any.
    pub wait_for_events: Option<u8>,
    /// Wait until no shard initializes.
    pub wait_for_no_initializing_shards: bool,
    /// How the names resolve.
    pub options: IndicesOptions,
    /// The awareness attribute of an awareness-attributes level.
    pub awareness_attribute: Option<String>,
    /// [`super::level`]'s ordinal.
    pub level: i32,
    /// Fail unless the manager has weighed this node in.
    pub ensure_node_weighed_in: bool,
    /// Whether the manager leaves out the levels below `level`.
    pub apply_level_at_transport_layer: bool,
}

impl ClusterHealthRequest {
    const WHAT: &'static str = "a cluster health request";

    /// `ClusterHealthRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let parent = TaskId::read(input)?;
        let cluster_manager_timeout = TimeValue::read(input)?;
        let local = input.bool(Self::WHAT)?;
        let indices = input.string_array(Self::WHAT)?;
        let timeout = TimeValue::read(input)?;
        let wait_for_status = if input.bool(Self::WHAT)? {
            Some(input.byte(Self::WHAT)?)
        } else {
            None
        };
        let wait_for_no_relocating_shards = input.bool(Self::WHAT)?;
        let wait_for_active_shards = input.int(Self::WHAT)?;
        let wait_for_nodes = input.string(Self::WHAT)?;
        let wait_for_events = if input.bool(Self::WHAT)? {
            Some(input.byte(Self::WHAT)?)
        } else {
            None
        };
        let wait_for_no_initializing_shards = input.bool(Self::WHAT)?;
        let options = IndicesOptions::read(input)?;
        let awareness_attribute = input.optional_string(Self::WHAT)?;
        let level = input.vint(Self::WHAT)?;
        let ensure_node_weighed_in = input.bool(Self::WHAT)?;
        let apply_level_at_transport_layer = input.bool(Self::WHAT)?;
        input.finish(Self::WHAT)?;
        Ok(Self {
            parent,
            cluster_manager_timeout,
            local,
            indices,
            timeout,
            wait_for_status,
            wait_for_no_relocating_shards,
            wait_for_active_shards,
            wait_for_nodes,
            wait_for_events,
            wait_for_no_initializing_shards,
            options,
            awareness_attribute,
            level,
            ensure_node_weighed_in,
            apply_level_at_transport_layer,
        })
    }

    /// `ClusterHealthRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        self.cluster_manager_timeout.write(out)?;
        out.bool(self.local)?;
        out.count(self.indices.len())?;
        for index in &self.indices {
            out.string(index)?;
        }
        self.timeout.write(out)?;
        optional_byte(out, self.wait_for_status)?;
        out.bool(self.wait_for_no_relocating_shards)?;
        out.int(self.wait_for_active_shards)?;
        out.string(&self.wait_for_nodes)?;
        optional_byte(out, self.wait_for_events)?;
        out.bool(self.wait_for_no_initializing_shards)?;
        self.options.write(out)?;
        out.optional_string(self.awareness_attribute.as_deref())?;
        out.vint(self.level)?;
        out.bool(self.ensure_node_weighed_in)?;
        out.bool(self.apply_level_at_transport_layer)?;
        Ok(())
    }
}

fn optional_byte(out: &mut Output<'_>, value: Option<u8>) -> Result<(), Error> {
    out.bool(value.is_some())?;
    if let Some(value) = value {
        out.byte(value)?;
    }
    Ok(())
}
