use std::net::{IpAddr, Ipv4Addr};

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::wire::{
    ApplyCommitRequest, Join, PublishResponse, PublishWithJoinResponse,
};
use oss_stock_leader::{Coordination, Effect, Finished, Form, Publication};
use oss_stock_manager::VoteCollection;
use oss_transport::node::{DiscoveryNode, NodeRole, TransportAddress};
use oss_transport::stream::TaskId;
use oss_transport::version::WireVersion;

use crate::support::state;

pub(crate) const TERM: i64 = 4;
pub(crate) const VERSION: i64 = 9;

pub(crate) fn node(id: &str, ephemeral: &str, manager: bool) -> DiscoveryNode {
    DiscoveryNode {
        name: id.into(),
        id: id.into(),
        ephemeral_id: ephemeral.into(),
        host_name: "10.0.0.1".into(),
        host_address: "10.0.0.1".into(),
        address: TransportAddress {
            ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            host: "10.0.0.1".into(),
            port: 9300,
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: if manager {
            vec![
                NodeRole::new("cluster_manager", "m", false),
                NodeRole::data(),
            ]
        } else {
            vec![NodeRole::data()]
        },
        version: WireVersion::SHELL,
    }
}

pub(crate) fn manager(id: &str) -> DiscoveryNode {
    node(id, &format!("{id}-eph"), true)
}

pub(crate) fn with_nodes(version: i64, nodes: &[DiscoveryNode]) -> ClusterState {
    let mut state = state(version);
    state.metadata.coordination.term = TERM;
    for node in nodes {
        state.nodes.nodes.insert(node.id.clone(), node.clone());
    }
    state
}

pub(crate) fn commit(source: &DiscoveryNode) -> ApplyCommitRequest {
    ApplyCommitRequest {
        parent: TaskId::EMPTY,
        source: source.clone(),
        term: TERM,
        version: VERSION,
    }
}

pub(crate) fn accepted(join: Option<Join>) -> PublishWithJoinResponse {
    PublishWithJoinResponse {
        publish: PublishResponse {
            term: TERM,
            version: VERSION,
        },
        join,
    }
}

pub(crate) fn vote(source: &DiscoveryNode, target: &DiscoveryNode) -> Join {
    Join {
        source: source.clone(),
        target: target.clone(),
        term: TERM,
        last_accepted_term: TERM,
        last_accepted_version: VERSION,
    }
}

/// A majority of `config` makes a quorum; the leader is `leader`.
pub(crate) struct Voters {
    leader: DiscoveryNode,
    config: Vec<String>,
    accepted: Vec<String>,
    committed: bool,
    pub(crate) refuse: Option<String>,
}

impl Voters {
    pub(crate) fn new(leader: &DiscoveryNode, config: &[&str]) -> Self {
        Self {
            leader: leader.clone(),
            config: config.iter().map(|id| (*id).to_owned()).collect(),
            accepted: Vec::new(),
            committed: false,
            refuse: None,
        }
    }

    fn quorum(&self, ids: impl Iterator<Item = String>) -> bool {
        let count = ids.filter(|id| self.config.contains(id)).count();
        count * 2 > self.config.len()
    }
}

impl Coordination for Voters {
    fn handle_publish_response(
        &mut self,
        source: &DiscoveryNode,
        response: PublishResponse,
    ) -> Result<Option<ApplyCommitRequest>, String> {
        assert_eq!(response.version, VERSION);
        if self.refuse.as_deref() == Some(source.id.as_str()) {
            return Err(format!("refused {}", source.id));
        }
        self.accepted.push(source.id.clone());
        if !self.committed && self.quorum(self.accepted.iter().cloned()) {
            self.committed = true;
            return Ok(Some(commit(&self.leader)));
        }
        Ok(None)
    }

    fn is_publish_quorum(&self, votes: &VoteCollection) -> bool {
        self.quorum(votes.nodes().iter().map(|n| n.id.clone()))
    }
}

pub(crate) fn sent(effects: &[Effect]) -> Vec<(String, Form)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Publish { to, form } => Some((to.id.clone(), *form)),
            _ => None,
        })
        .collect()
}

pub(crate) fn three() -> (
    DiscoveryNode,
    DiscoveryNode,
    DiscoveryNode,
    Publication,
    Voters,
) {
    let (a, b, c) = (manager("a"), manager("b"), manager("c"));
    let nodes = [a.clone(), b.clone(), c.clone()];
    let publication = Publication::new(
        &with_nodes(VERSION, &nodes),
        &with_nodes(8, &nodes),
        &a,
        1_000,
    )
    .unwrap();
    let voters = Voters::new(&a, &["a", "b", "c"]);
    (a, b, c, publication, voters)
}

pub(crate) fn finished(effects: &[Effect]) -> Option<&Finished> {
    effects.iter().find_map(|e| match e {
        Effect::Finished(finished) => Some(finished),
        _ => None,
    })
}
