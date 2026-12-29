//! The member's side of a write's mapping growth: the cluster as this
//! node's committed state shows it, the manager reached over the member's
//! transport client, and the gate the writer's shards ask before they take
//! a write's new fields.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use oss_transport::client::{Call, CallError, Client, PeerId};
use oss_transport::node::DiscoveryNode;
use oss_writer::mapping::Mapping;

use super::super::catalog::mapping::{inflate, stock_mapping};
use super::super::committed::Committed;
use super::super::data_plane::Settled;
use super::super::placement::is_marked;
use super::grow::Grow;
use super::mapping_put::{AUTO_PUT, AutoPut, Cluster, Put, names_all};
use crate::writer::GrowthGate;

/// `IndexMetadata`'s uuid setting.
const UUID_KEY: &str = "index.uuid";

/// How many indices' mappings a member keeps read; past it the cache
/// starts again.
const CACHED: usize = 64;

/// The cluster as the last state this node committed shows it, each
/// index's mapping read once a state version.
pub(crate) struct InState {
    committed: Arc<Committed>,
    /// By index uuid: the state version read at, and its mapping.
    read: Mutex<HashMap<String, (i64, Arc<Mapping>)>>,
}

impl InState {
    pub(crate) fn new(committed: Arc<Committed>) -> Self {
        Self {
            committed,
            read: Mutex::default(),
        }
    }
}

impl Cluster for InState {
    fn manager(&self) -> Option<DiscoveryNode> {
        let state = self.committed.get()?;
        let id = state.nodes.cluster_manager.as_deref()?;
        state.nodes.nodes.get(id).cloned()
    }

    fn mapping(&self, index: &str, uuid: &str) -> Option<Arc<Mapping>> {
        let state = self.committed.get()?;
        let metadata = state.metadata.indices.get(index)?;
        if metadata.settings.get(UUID_KEY).map(AsRef::<str>::as_ref) != Some(uuid) {
            return None;
        }
        let mut read = self.read.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((version, mapping)) = read.get(uuid)
            && *version == state.version
        {
            return Some(Arc::clone(mapping));
        }
        // A mapping that does not read holds nothing: the write waits, then
        // fails with the timeout.
        // A marked index's writers read its mapping as a serverless one; a
        // stock copy, as the k-NN plugin writes its vector fields.
        let mapping = Arc::new(if is_marked(&metadata.settings) {
            match metadata.mappings.iter().next() {
                None => Mapping::default(),
                Some((_, held)) => inflate(&held.source.bytes)
                    .ok()
                    .and_then(|json| Mapping::from_descriptor(Some(&json)).ok())?,
            }
        } else {
            stock_mapping(metadata).ok()?
        });
        if read.len() >= CACHED {
            read.clear();
        }
        // ALLOC: one entry an index whose writes grew its mapping, at most CACHED.
        read.insert(uuid.to_owned(), (state.version, Arc::clone(&mapping)));
        Some(mapping)
    }
}

/// Sends a mapping update over the member's transport client.
pub(crate) struct OverTransport(pub(crate) Arc<Client>);

impl Put for OverTransport {
    fn put(
        &self,
        to: &DiscoveryNode,
        body: &[u8],
        deadline: Instant,
        give_up: &dyn Fn() -> bool,
    ) -> Result<(), CallError> {
        let port = u16::try_from(to.address.port)
            .map_err(|_| CallError::WrongPeer("a manager whose port is out of range"))?;
        let peer = PeerId {
            address: SocketAddr::new(to.address.ip, port),
            // ALLOC: one ephemeral id a mapping update.
            ephemeral_id: Some(to.ephemeral_id.clone()),
            zone: None,
        };
        let call = Call {
            action: AUTO_PUT,
            headers: &[],
            compress: false,
            deadline,
        };
        self.0
            .call_until(&peer, call, give_up, |out| out.bytes(body))
            .map(|_| ())
    }
}

/// The gate of a member's writer: a write's new fields are taken once the
/// cluster's mapping names each of them, with the types it gives them.
pub(crate) struct Gate(pub(crate) Arc<dyn Cluster>);

impl GrowthGate for Gate {
    fn held(&self, index: &str, uuid: &str, addition: &Mapping) -> Option<Arc<Mapping>> {
        self.0
            .mapping(index, uuid)
            .filter(|held| names_all(held, addition))
    }
}

/// A member's grower, over its committed state, its transport client and
/// the states its data plane settles.
pub(crate) fn grower(
    committed: &Arc<Committed>,
    client: &Arc<Client>,
    settled: &Settled,
) -> Arc<dyn Grow> {
    let stopping = Arc::clone(committed);
    Arc::new(AutoPut::new(
        Arc::new(InState::new(Arc::clone(committed))),
        Arc::new(OverTransport(Arc::clone(client))),
        settled,
        Arc::new(move || stopping.is_closed()),
    ))
}

/// The gate a member's writer takes a write's new fields through, over its
/// committed state.
pub(crate) fn gate(committed: &Arc<Committed>) -> Arc<dyn GrowthGate> {
    Arc::new(Gate(Arc::new(InState::new(Arc::clone(committed)))))
}
