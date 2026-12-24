//! The cluster state (`ClusterState`) and its diff (`ClusterStateDiff`).
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/ClusterState.java`
//! (`readFrom`, `writeTo`, `ClusterStateDiff`) at 3.10.0.

use oss_transport::stream::{Input, Output};

use crate::blocks::ClusterBlocks;
use crate::ctx::WireCtx;
use crate::custom::{Custom, CustomDiff, CustomScope, CustomsCodec, read_customs, write_customs};
use crate::diff::{CompleteDiff, MapDiff};
use crate::error::StateError;
use crate::map::Map;
use crate::metadata::{Metadata, MetadataDiff};
use crate::nodes::DiscoveryNodes;
use crate::routing::{RoutingTable, RoutingTableDiff};

const WHAT: &str = "a cluster state";

/// `ClusterState`.
#[derive(Debug, Clone, PartialEq)]
pub struct ClusterState {
    /// `cluster.name`.
    pub cluster_name: String,
    /// The state's version.
    pub version: i64,
    /// The state's uuid, new with every version.
    pub state_uuid: String,
    /// The metadata.
    pub metadata: Metadata,
    /// The routing table.
    pub routing_table: RoutingTable,
    /// The nodes.
    pub nodes: DiscoveryNodes,
    /// The blocks.
    pub blocks: ClusterBlocks,
    /// `ClusterState.Custom`s by name.
    pub customs: Map<String, Box<dyn Custom>>,
    /// `minimumClusterManagerNodesOnPublishingClusterManager`.
    pub minimum_cluster_manager_nodes: i32,
}

impl ClusterState {
    /// `ClusterState.readFrom`.
    ///
    /// # Errors
    ///
    /// As the stream reads; [`StateError::UnknownCustom`] for a custom no
    /// codec decodes.
    pub fn read(input: &mut Input<'_>, ctx: &WireCtx<'_>) -> Result<Self, StateError> {
        Ok(Self {
            cluster_name: input.string(WHAT)?,
            version: input.long(WHAT)?,
            state_uuid: input.string(WHAT)?,
            metadata: Metadata::read(input, ctx)?,
            routing_table: RoutingTable::read(input)?,
            nodes: DiscoveryNodes::read(input)?,
            blocks: ClusterBlocks::read(input)?,
            customs: read_customs(input, CustomScope::ClusterState, ctx)?,
            minimum_cluster_manager_nodes: input.vint(WHAT)?,
        })
    }

    /// Reads a whole state from `bytes`, refusing bytes left over.
    ///
    /// # Errors
    ///
    /// As [`Self::read`]; malformed when bytes follow the state.
    pub fn from_bytes(bytes: &[u8], ctx: &WireCtx<'_>) -> Result<Self, StateError> {
        let mut input = Input::new(bytes);
        let state = Self::read(&mut input, ctx)?;
        input.finish(WHAT)?;
        Ok(state)
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>, ctx: &WireCtx<'_>) -> Result<(), StateError> {
        out.string(&self.cluster_name)?;
        out.long(self.version)?;
        out.string(&self.state_uuid)?;
        self.metadata.write(out, ctx)?;
        self.routing_table.write(out)?;
        self.nodes.write(out)?;
        self.blocks.write(out)?;
        write_customs(out, &self.customs, ctx)?;
        Ok(out.vint(self.minimum_cluster_manager_nodes)?)
    }
}

/// `ClusterStateDiff`.
#[derive(Debug, Clone)]
pub struct ClusterStateDiff {
    /// `cluster.name`.
    pub cluster_name: String,
    /// The uuid of the state the diff applies to.
    pub from_uuid: String,
    /// The uuid of the state it makes.
    pub to_uuid: String,
    /// The version of the state it makes.
    pub to_version: i64,
    /// The routing table's change.
    pub routing_table: RoutingTableDiff,
    /// The nodes after, when they changed.
    pub nodes: CompleteDiff<DiscoveryNodes>,
    /// The metadata's change.
    pub metadata: MetadataDiff,
    /// The blocks after, when they changed.
    pub blocks: CompleteDiff<ClusterBlocks>,
    /// Custom changes.
    pub customs: MapDiff<String, Box<dyn Custom>, Box<dyn CustomDiff>>,
    /// `minimumClusterManagerNodesOnPublishingClusterManager` after.
    pub minimum_cluster_manager_nodes: i32,
}

impl ClusterStateDiff {
    /// `ClusterState.readDiffFrom`.
    ///
    /// # Errors
    ///
    /// As the stream reads; [`StateError::UnknownCustom`] for a custom no
    /// codec decodes.
    pub fn read(input: &mut Input<'_>, ctx: &WireCtx<'_>) -> Result<Self, StateError> {
        let customs = CustomsCodec {
            scope: CustomScope::ClusterState,
            ctx,
        };
        Ok(Self {
            cluster_name: input.string(WHAT)?,
            from_uuid: input.string(WHAT)?,
            to_uuid: input.string(WHAT)?,
            to_version: input.long(WHAT)?,
            routing_table: RoutingTableDiff::read(input)?,
            nodes: CompleteDiff::read(input, DiscoveryNodes::read)?,
            metadata: MetadataDiff::read(input, ctx)?,
            blocks: CompleteDiff::read(input, ClusterBlocks::read)?,
            customs: MapDiff::read(input, &customs)?,
            minimum_cluster_manager_nodes: input.vint(WHAT)?,
        })
    }

    /// Reads a whole diff from `bytes`, refusing bytes left over.
    ///
    /// # Errors
    ///
    /// As [`Self::read`]; malformed when bytes follow the diff.
    pub fn from_bytes(bytes: &[u8], ctx: &WireCtx<'_>) -> Result<Self, StateError> {
        let mut input = Input::new(bytes);
        let diff = Self::read(&mut input, ctx)?;
        input.finish(WHAT)?;
        Ok(diff)
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>, ctx: &WireCtx<'_>) -> Result<(), StateError> {
        out.string(&self.cluster_name)?;
        out.string(&self.from_uuid)?;
        out.string(&self.to_uuid)?;
        out.long(self.to_version)?;
        self.routing_table.write(out)?;
        self.nodes.write(out, |o, n| n.write(o))?;
        self.metadata.write(out, ctx)?;
        self.blocks.write(out, |o, b| b.write(o))?;
        let customs = CustomsCodec {
            scope: CustomScope::ClusterState,
            ctx,
        };
        self.customs.write(out, &customs)?;
        Ok(out.vint(self.minimum_cluster_manager_nodes)?)
    }

    /// The state after, from `before` (`ClusterStateDiff.apply`): `before`
    /// itself when it already is the state the diff makes.
    ///
    /// # Errors
    ///
    /// [`StateError::DiffMismatch`] when `before` is not the state the diff
    /// was made from (Java's `IncompatibleClusterStateVersionException`),
    /// or a part does not apply.
    pub fn apply(
        &self,
        before: &ClusterState,
        ctx: &WireCtx<'_>,
    ) -> Result<ClusterState, StateError> {
        if self.to_uuid == before.state_uuid {
            return Ok(before.clone());
        }
        if self.from_uuid != before.state_uuid {
            return Err(StateError::mismatch(
                WHAT,
                format!(
                    "made from state [{}], given state [{}] version {}",
                    self.from_uuid, before.state_uuid, before.version
                ),
            ));
        }
        let customs = CustomsCodec {
            scope: CustomScope::ClusterState,
            ctx,
        };
        Ok(ClusterState {
            cluster_name: self.cluster_name.clone(),
            version: self.to_version,
            state_uuid: self.to_uuid.clone(),
            metadata: self.metadata.apply(&before.metadata, ctx)?,
            routing_table: self.routing_table.apply(&before.routing_table)?,
            nodes: self.nodes.apply(&before.nodes),
            blocks: self.blocks.apply(&before.blocks),
            customs: self.customs.apply(&before.customs, &customs)?,
            minimum_cluster_manager_nodes: self.minimum_cluster_manager_nodes,
        })
    }
}
