//! `cluster:monitor/state`: a node asks the elected cluster manager for
//! parts of the cluster state, as `GET _cluster/state` does through a Java
//! node whose own state is behind the manager's.
//!
//! Ported from `server/src/main/java/org/opensearch/action/admin/cluster/state/ClusterStateRequest.java`
//! and `ClusterStateResponse.java` at 3.10.0. The answer is the cluster
//! name, the state when one is answered, and whether a wait for a
//! metadata version ran out; a writer of the state is passed in, as this
//! crate does not own its type.

use oss_transport::stream::{Input, Output, TaskId};

use crate::Error;
use crate::common::TimeValue;
use crate::search::context::IndicesOptions;

/// `ClusterStateAction.NAME`.
pub const ACTION: &str = "cluster:monitor/state";

/// `cluster:monitor/state`'s request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterStateRequest {
    /// The request's parent task.
    pub parent: TaskId,
    /// How long the request may wait for a manager.
    pub cluster_manager_timeout: TimeValue,
    /// Whether the receiving node answers from its own state.
    pub local: bool,
    /// Whether the routing table is asked for.
    pub routing_table: bool,
    /// Whether the nodes are asked for.
    pub nodes: bool,
    /// Whether the metadata is asked for.
    pub metadata: bool,
    /// Whether the blocks are asked for.
    pub blocks: bool,
    /// Whether the state's customs are asked for.
    pub customs: bool,
    /// The indices whose routing and metadata are kept; none keeps all.
    pub indices: Vec<String>,
    /// How the names resolve.
    pub options: IndicesOptions,
    /// How long to wait for `wait_for_metadata_version`.
    pub wait_for_timeout: TimeValue,
    /// The metadata version the answer waits for, when set.
    pub wait_for_metadata_version: Option<i64>,
}

impl ClusterStateRequest {
    const WHAT: &'static str = "a cluster state request";

    /// `ClusterStateRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let parent = TaskId::read(input)?;
        let cluster_manager_timeout = TimeValue::read(input)?;
        let local = input.bool(Self::WHAT)?;
        let routing_table = input.bool(Self::WHAT)?;
        let nodes = input.bool(Self::WHAT)?;
        let metadata = input.bool(Self::WHAT)?;
        let blocks = input.bool(Self::WHAT)?;
        let customs = input.bool(Self::WHAT)?;
        let indices = input.string_array(Self::WHAT)?;
        let options = IndicesOptions::read(input)?;
        let wait_for_timeout = TimeValue::read(input)?;
        let wait_for_metadata_version = if input.bool(Self::WHAT)? {
            Some(input.long(Self::WHAT)?)
        } else {
            None
        };
        input.finish(Self::WHAT)?;
        Ok(Self {
            parent,
            cluster_manager_timeout,
            local,
            routing_table,
            nodes,
            metadata,
            blocks,
            customs,
            indices,
            options,
            wait_for_timeout,
            wait_for_metadata_version,
        })
    }

    /// `ClusterStateRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        self.cluster_manager_timeout.write(out)?;
        out.bool(self.local)?;
        out.bool(self.routing_table)?;
        out.bool(self.nodes)?;
        out.bool(self.metadata)?;
        out.bool(self.blocks)?;
        out.bool(self.customs)?;
        out.count(self.indices.len())?;
        for index in &self.indices {
            out.string(index)?;
        }
        self.options.write(out)?;
        self.wait_for_timeout.write(out)?;
        match self.wait_for_metadata_version {
            Some(version) => {
                out.bool(true)?;
                out.long(version)?;
            }
            None => out.bool(false)?,
        }
        Ok(())
    }
}

/// Writes a cluster state (`ClusterState.writeTo`).
pub type StateWriter<'w> = &'w mut dyn FnMut(&mut Output<'_>) -> Result<(), Error>;

/// `ClusterStateResponse.writeTo`: the cluster name, then the state as
/// `state` writes it (`ClusterState.writeTo`) when there is one, then
/// whether a wait ran out.
///
/// # Errors
///
/// Past the writer's limit, or as `state` fails.
pub fn write_response(
    out: &mut Output<'_>,
    cluster_name: &str,
    state: Option<StateWriter<'_>>,
    wait_timed_out: bool,
) -> Result<(), Error> {
    out.string(cluster_name)?;
    match state {
        Some(write) => {
            out.bool(true)?;
            write(out)?;
        }
        None => out.bool(false)?,
    }
    out.bool(wait_timed_out)?;
    Ok(())
}
