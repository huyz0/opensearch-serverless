//! The settings a service is built with, each a builder on [`MlService`].

use std::sync::Arc;

use super::{AgentLimits, MlService, local, outbound};

impl MlService {
    /// Keeps conversational memory in `store`.
    #[must_use]
    pub fn with_memory(mut self, store: Arc<dyn super::MemoryStore>) -> Self {
        self.memory = Some(store);
        self
    }

    /// Lets this node deploy local models within `local`'s memory.
    #[must_use]
    pub fn with_local(mut self, local: local::Local) -> Self {
        self.local = Some(local);
        self
    }

    /// Lets the search tool of an agent search through `search`.
    #[must_use]
    pub fn with_search(mut self, search: Arc<dyn crate::ad_route::WindowSearch>) -> Self {
        self.search = Some(search);
        self
    }

    /// Sets the bounds of an agent run.
    #[must_use]
    pub fn with_agent_limits(mut self, limits: AgentLimits) -> Self {
        self.agent_limits = limits;
        self
    }

    /// Replaces the client connectors call through.
    #[must_use]
    pub fn with_outbound(mut self, outbound: outbound::Outbound) -> Self {
        self.outbound = outbound;
        self
    }

    /// How long an opened connector is kept between predicts.
    #[must_use]
    pub fn with_cache_ttl(mut self, ttl: std::time::Duration) -> Self {
        self.cache_ttl = ttl;
        self
    }

    /// The id this node shows as a model's worker node.
    #[must_use]
    pub fn with_node_id(mut self, node_id: &str) -> Self {
        // ALLOC: one copy of the node id, once.
        node_id.clone_into(&mut self.node_id);
        self
    }

    /// The endpoints a connector may name; with none set, none is trusted.
    #[must_use]
    pub fn with_trusted(mut self, trusted: oss_ml::connector::Trusted) -> Self {
        self.trusted = trusted;
        self
    }

    /// The URLs a local model may be fetched from; with none set, none is trusted.
    #[must_use]
    pub fn with_trusted_url(mut self, trusted: oss_ml::connector::Trusted) -> Self {
        self.trusted_url = trusted;
        self
    }

    /// As [`MlService::new`], with the age a claim must reach before a register may take
    /// it over from a group that never came to be.
    #[must_use]
    pub fn with_stale_claim_millis(mut self, millis: u64) -> Self {
        self.stale_millis = millis;
        self
    }
}
