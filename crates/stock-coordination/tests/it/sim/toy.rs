//! A toy cluster state, standing in for the real one (the stock cluster-state model):
//! the fields the follower reads, the node list, and a marker for a
//! custom the node cannot read. A diff names the state it applies to.

use oss_stock_coordination::wire::{Publication, Rejection, RejectionKind, decode, encode};
use oss_stock_coordination::{Applier, StateSummary, is_cluster_manager_eligible};
use oss_transport::WireError;
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::{Input, Output};

/// A toy cluster state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToyState {
    pub term: i64,
    pub version: i64,
    pub uuid: String,
    pub cluster_uuid: String,
    pub cluster_uuid_committed: bool,
    pub manager: Option<String>,
    pub nodes: Vec<DiscoveryNode>,
    /// A custom the follower cannot read, by name.
    pub unknown_custom: Option<String>,
}

impl ToyState {
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.long(self.term)?;
        out.long(self.version)?;
        out.string(&self.uuid)?;
        out.string(&self.cluster_uuid)?;
        out.bool(self.cluster_uuid_committed)?;
        out.optional_string(self.manager.as_deref())?;
        out.count(self.nodes.len())?;
        for node in &self.nodes {
            node.write(out, true)?;
        }
        out.optional_string(self.unknown_custom.as_deref())
    }

    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        let term = input.long("toy")?;
        let version = input.long("toy")?;
        let uuid = input.string("toy")?;
        let cluster_uuid = input.string("toy")?;
        let cluster_uuid_committed = input.bool("toy")?;
        let manager = input.optional_string("toy")?;
        let count = input.count(1, "toy")?;
        let mut nodes = Vec::new();
        for _ in 0..count {
            nodes.push(DiscoveryNode::read(input)?);
        }
        let unknown_custom = input.optional_string("toy")?;
        Ok(Self {
            term,
            version,
            uuid,
            cluster_uuid,
            cluster_uuid_committed,
            manager,
            nodes,
            unknown_custom,
        })
    }

    pub fn bytes(&self) -> Vec<u8> {
        encode(1 << 20, |out| self.write(out)).unwrap()
    }

    /// A diff: the base state's uuid, then the whole new state.
    pub fn diff_bytes(&self, base_uuid: &str) -> Vec<u8> {
        encode(1 << 20, |out| {
            out.string(base_uuid)?;
            self.write(out)
        })
        .unwrap()
    }

    pub fn summary(&self) -> StateSummary {
        let manager = self
            .manager
            .as_ref()
            .and_then(|id| self.nodes.iter().find(|node| &node.id == id).cloned());
        StateSummary {
            term: self.term,
            version: self.version,
            state_uuid: self.uuid.clone(),
            cluster_uuid: self.cluster_uuid.clone(),
            cluster_uuid_committed: self.cluster_uuid_committed,
            cluster_manager: manager,
            cluster_manager_nodes: self
                .nodes
                .iter()
                .filter(|node| is_cluster_manager_eligible(node))
                .cloned()
                .collect(),
        }
    }
}

/// The follower's applier over toy states.
#[derive(Debug, Default)]
pub struct ToyApplier {
    pub last_seen: Option<ToyState>,
    pending: Option<ToyState>,
    /// The state committed and not yet applied.
    committed: Option<ToyState>,
    /// Every committed state applied, in order.
    pub applied: Vec<ToyState>,
    /// How often the join validators ran on a pending state.
    pub pending_validations: u32,
    /// When set, the join validators refuse with this message.
    pub refuse_validation: Option<String>,
    /// Every durable write asked for, in order: `term 3`, `pending 2/1`,
    /// `commit 2/1`.
    pub stored: Vec<String>,
    /// When set, every durable write fails with this message.
    pub fail_store: Option<String>,
}

impl ToyApplier {
    fn checked(state: ToyState) -> Result<ToyState, Rejection> {
        if let Some(name) = &state.unknown_custom {
            return Err(Rejection {
                kind: RejectionKind::IllegalArgument,
                message: format!(
                    "Unknown NamedWriteable [org.opensearch.cluster.metadata.Metadata$Custom][{name}]"
                ),
            });
        }
        Ok(state)
    }

    /// Applies the committed state, as the host does on `Effect::Apply`.
    pub fn apply_committed(&mut self, term: i64, version: i64) {
        let state = self.committed.take().expect("a state was committed");
        assert_eq!(
            (state.term, state.version),
            (term, version),
            "the state applied is the one committed"
        );
        self.applied.push(state);
    }
}

impl ToyApplier {
    fn store(&mut self, what: String) -> Result<(), Rejection> {
        if let Some(message) = &self.fail_store {
            return Err(Rejection {
                kind: RejectionKind::IllegalState,
                message: message.clone(),
            });
        }
        self.stored.push(what);
        Ok(())
    }
}

impl Applier for ToyApplier {
    fn store_term(&mut self, term: i64) -> Result<(), Rejection> {
        self.store(format!("term {term}"))
    }

    fn store_pending(&mut self) -> Result<(), Rejection> {
        let pending = self.pending.as_ref().expect("a pending state is stored");
        let what = format!("pending {}/{}", pending.term, pending.version);
        self.store(what)
    }

    fn store_commit(&mut self, term: i64, version: i64) -> Result<(), Rejection> {
        self.store(format!("commit {term}/{version}"))
    }

    fn read(&mut self, publication: &Publication) -> Result<StateSummary, Rejection> {
        let unreadable = |err: WireError| Rejection {
            kind: RejectionKind::IllegalArgument,
            message: err.to_string(),
        };
        let state = if publication.is_full() {
            decode(publication.state(), "toy", ToyState::read).map_err(unreadable)?
        } else {
            let (base, state) = decode(publication.state(), "toy diff", |input| {
                Ok((input.string("toy")?, ToyState::read(input)?))
            })
            .map_err(unreadable)?;
            match &self.last_seen {
                None => {
                    return Err(Rejection::incompatible(
                        "have no local cluster state".into(),
                    ));
                }
                Some(seen) if seen.uuid != base => {
                    return Err(Rejection::incompatible(format!(
                        "Expected diff for version {} with uuid {} got uuid {base}",
                        state.version - 1,
                        seen.uuid
                    )));
                }
                Some(_) => state,
            }
        };
        let state = Self::checked(state)?;
        let summary = state.summary();
        self.pending = Some(state);
        Ok(summary)
    }

    fn accept(&mut self) {
        self.last_seen = self.pending.take();
    }

    fn discard(&mut self) {
        self.pending = None;
    }

    fn commit(&mut self, term: i64, version: i64) {
        let state = self.last_seen.clone().expect("a state was accepted");
        assert_eq!((state.term, state.version), (term, version));
        self.committed = Some(state);
    }

    fn validate_pending(&mut self) -> Result<(), Rejection> {
        self.pending_validations += 1;
        match &self.refuse_validation {
            Some(message) => Err(Rejection {
                kind: RejectionKind::IllegalState,
                message: message.clone(),
            }),
            None => Ok(()),
        }
    }

    fn validate(&mut self, state: &[u8]) -> Result<StateSummary, Rejection> {
        let state = decode(state, "toy", ToyState::read).map_err(|err| Rejection {
            kind: RejectionKind::IllegalArgument,
            message: err.to_string(),
        })?;
        Ok(Self::checked(state)?.summary())
    }
}
