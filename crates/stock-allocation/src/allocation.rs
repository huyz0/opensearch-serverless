//! `RoutingAllocation`: what deciders read in one round.
//!
//! Ported from `routing/allocation/RoutingAllocation.java` and
//! `AwarenessAttributeValues.java` at 3.10.0: the round's copies, the
//! state's metadata and nodes, the cluster settings (node settings under
//! the persistent and transient ones), the clock, the shards a round
//! keeps off some nodes, the debug mode, and the awareness values the
//! round has worked out.

use std::borrow::Cow;
use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_cluster_state::wire::settings::Settings;
use oss_transport::node::DiscoveryNode;

use crate::cluster_info::ClusterInfo;
use crate::copy::ShardId;
use crate::deciders::disk_settings::{DiskRound, DiskSettings};
use crate::deciders::filter_groups::FilterGroups;
use crate::decision::{Decision, Kind};
use crate::error::AllocationError;
use crate::metadata_update::index_safe;
use crate::nodes::RoutingNodes;
use crate::settings::cluster_settings;

/// `RoutingAllocation.DebugMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebugMode {
    /// Decisions carry no labels; the first no ends a composite.
    Off,
    /// Every decider's answer is kept, with its explanation.
    On,
    /// As `On`, without the yes answers.
    ExcludeYes,
}

/// One round's view for the deciders.
pub struct RoutingAllocation<'a> {
    nodes: Cow<'a, RoutingNodes>,
    state: &'a ClusterState,
    settings: Settings,
    nanos: i64,
    debug: DebugMode,
    ignore_disable: bool,
    ignored: HashMap<ShardId, HashSet<String>>,
    pending_fetch: bool,
    awareness: RefCell<HashMap<(String, bool), HashSet<String>>>,
    info: &'a ClusterInfo,
    disk: OnceCell<Result<DiskRound, AllocationError>>,
    cluster_filters: OnceCell<FilterGroups>,
    index_filters: RefCell<HashMap<String, Rc<FilterGroups>>>,
}

impl<'a> RoutingAllocation<'a> {
    /// A round over `nodes` built from `state`, with `node_settings`
    /// under the state's cluster settings, at `nanos`.
    pub fn new(
        nodes: &'a RoutingNodes,
        state: &'a ClusterState,
        node_settings: &Settings,
        nanos: i64,
    ) -> Self {
        Self::over(Cow::Borrowed(nodes), state, node_settings, nanos)
    }

    /// A round that owns `nodes`, so its allocators can move copies
    /// between the deciders' questions.
    pub fn owning(
        nodes: RoutingNodes,
        state: &'a ClusterState,
        node_settings: &Settings,
        nanos: i64,
    ) -> Self {
        Self::over(Cow::Owned(nodes), state, node_settings, nanos)
    }

    fn over(
        nodes: Cow<'a, RoutingNodes>,
        state: &'a ClusterState,
        node_settings: &Settings,
        nanos: i64,
    ) -> Self {
        Self {
            nodes,
            state,
            settings: cluster_settings(node_settings, &state.metadata),
            nanos,
            debug: DebugMode::Off,
            ignore_disable: false,
            ignored: HashMap::new(),
            pending_fetch: false,
            awareness: RefCell::new(HashMap::new()),
            info: ClusterInfo::empty(),
            disk: OnceCell::new(),
            cluster_filters: OnceCell::new(),
            index_filters: RefCell::new(HashMap::new()),
        }
    }

    /// The round with `info` as its cluster info (empty by default).
    #[must_use]
    pub fn with_cluster_info(mut self, info: &'a ClusterInfo) -> Self {
        self.info = info;
        self.disk = OnceCell::new();
        self
    }

    /// `clusterInfo()`.
    pub fn cluster_info(&self) -> &'a ClusterInfo {
        self.info
    }

    /// The disk decider's settings and counts, read once a round.
    pub(crate) fn disk(&self) -> Result<&DiskRound, AllocationError> {
        self.disk
            .get_or_init(|| {
                let settings = DiskSettings::read(&self.settings)?;
                let data_nodes = self
                    .state
                    .nodes
                    .nodes
                    .iter()
                    .filter(|(_, n)| n.roles.iter().any(|r| r.can_contain_data))
                    .count();
                Ok(DiskRound {
                    settings,
                    data_nodes,
                    averages: self.info.averages(),
                })
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// The cluster require, include and exclude filters, read once a
    /// round.
    pub(crate) fn cluster_filters(&self) -> &FilterGroups {
        // ALLOC: one set of filters per round.
        self.cluster_filters
            .get_or_init(|| FilterGroups::read(&self.settings, "cluster.routing.allocation"))
    }

    /// An index's require, include and exclude filters: read once a
    /// round for each of the round's own indices asked about, and afresh
    /// for metadata that is not the round's (as Java reads them from the
    /// metadata it is given).
    pub(crate) fn index_filters(&self, index: &IndexMetadata) -> Rc<FilterGroups> {
        let read = || {
            // ALLOC: one set of filters per index read.
            Rc::new(FilterGroups::read(
                &index.settings,
                "index.routing.allocation",
            ))
        };
        let own = self
            .state
            .metadata
            .indices
            .get(&index.name)
            .is_some_and(|held| std::ptr::eq(held.as_ref(), index));
        if !own {
            return read();
        }
        if let Some(groups) = self.index_filters.borrow().get(&index.name) {
            return Rc::clone(groups);
        }
        let groups = read();
        // ALLOC: one entry per index of the round's state asked about.
        self.index_filters
            .borrow_mut()
            .insert(index.name.clone(), Rc::clone(&groups));
        groups
    }

    /// `setDebugMode`.
    pub fn set_debug(&mut self, debug: DebugMode) {
        self.debug = debug;
    }

    /// `getDebugMode`.
    pub fn debug(&self) -> DebugMode {
        self.debug
    }

    /// `debugDecision()`: whether answers carry their reasons.
    pub fn debugging(&self) -> bool {
        self.debug != DebugMode::Off
    }

    /// The round's copies.
    pub fn routing_nodes(&self) -> &RoutingNodes {
        &self.nodes
    }

    /// The round's copies, to move (a borrowed round copies them first).
    pub(crate) fn routing_nodes_mut(&mut self) -> &mut RoutingNodes {
        self.nodes.to_mut()
    }

    /// The round's copies once it is over.
    pub fn into_routing_nodes(self) -> RoutingNodes {
        self.nodes.into_owned()
    }

    /// The state the round started from.
    pub fn state(&self) -> &'a ClusterState {
        self.state
    }

    /// The cluster settings deciders read.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// `getCurrentNanoTime`.
    pub fn nanos(&self) -> i64 {
        self.nanos
    }

    /// `metadata().getIndexSafe(index)`.
    ///
    /// # Errors
    ///
    /// [`AllocationError::IndexNotFound`] when the metadata lacks it.
    pub fn index(&self, shard: &ShardId) -> Result<&IndexMetadata, AllocationError> {
        index_safe(&self.state.metadata, shard)
    }

    /// `addIgnoreShardForNode`.
    pub fn ignore_shard_for_node(&mut self, shard: &ShardId, node: &str) {
        // ALLOC: one entry per shard a round keeps off a node.
        self.ignored
            .entry(shard.clone())
            .or_default()
            .insert(node.to_owned());
    }

    /// `ignoreDisable(true)`: a round of reroute commands, which the
    /// enable decider lets through.
    pub fn set_ignore_disable(&mut self, ignore: bool) {
        self.ignore_disable = ignore;
    }

    /// `ignoreDisable()`.
    pub fn ignore_disable(&self) -> bool {
        self.ignore_disable
    }

    /// The nodes the round keeps `shard` off (`getIgnoreNodes`).
    pub(crate) fn ignored_nodes(&self, shard: &ShardId) -> Vec<String> {
        self.ignored
            .get(shard)
            .map(|n| n.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// `setHasPendingAsyncFetch`: a copy waits for data nodes' answers.
    pub(crate) fn set_pending_fetch(&mut self) {
        self.pending_fetch = true;
    }

    /// `hasPendingAsyncFetch`: rebalancing waits for the answers too.
    pub(crate) fn pending_fetch(&self) -> bool {
        self.pending_fetch
    }

    /// `shouldIgnoreShardForNode`.
    pub fn ignores(&self, shard: &ShardId, node: &str) -> bool {
        self.ignored.get(shard).is_some_and(|n| n.contains(node))
    }

    /// `decision(decision, label, reason, params)`: the bare constant
    /// unless debugging, else the answer with its explanation.
    pub fn decision(
        &self,
        kind: Kind,
        label: &'static str,
        explain: impl FnOnce() -> String,
    ) -> Decision {
        self.decision_maybe_labelled(kind, Some(label), explain)
    }

    /// `decision` with a label that may be missing, as Java's may be null.
    pub fn decision_maybe_labelled(
        &self,
        kind: Kind,
        label: Option<&'static str>,
        explain: impl FnOnce() -> String,
    ) -> Decision {
        if self.debugging() {
            return Decision::Single {
                kind,
                label,
                explanation: Some(explain()),
            };
        }
        match kind {
            Kind::Yes => Decision::YES,
            Kind::No => Decision::NO,
            Kind::Throttle => Decision::THROTTLE,
        }
    }

    /// `awarenessAttributeValues`: the values of `attribute` on the
    /// round's nodes of the copy's kind, leaving out nodes the cluster
    /// exclude filter matches; worked out once a round.
    pub fn awareness_values(&self, attribute: &str, search_only: bool) -> HashSet<String> {
        let key = (attribute.to_owned(), search_only);
        if let Some(values) = self.awareness.borrow().get(&key) {
            return values.clone();
        }
        let exclude = &self.cluster_filters().exclude;
        let mut values = HashSet::new();
        for id in self.nodes.node_ids_in_java_order() {
            let Some(node) = self.nodes.node(&id).and_then(|n| n.node.as_ref()) else {
                continue;
            };
            if is_search_node(node) != search_only {
                continue;
            }
            if exclude.as_ref().is_some_and(|f| f.matches(node)) {
                continue;
            }
            if let Some((_, value)) = node.attributes.iter().find(|(k, _)| k == attribute) {
                // ALLOC: one value per distinct attribute value.
                values.insert(value.clone());
            }
        }
        // ALLOC: one memo entry per attribute asked in the round.
        self.awareness.borrow_mut().insert(key, values.clone());
        values
    }
}

/// `DiscoveryNode.isSearchNode`: the node has the search role.
pub(crate) fn is_search_node(node: &DiscoveryNode) -> bool {
    node.roles.iter().any(|r| r.name == "search")
}
