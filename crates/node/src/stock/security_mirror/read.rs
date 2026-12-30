//! The designated member's read of the stock cluster's security documents:
//! each of the mirror's types from the config index's primary, realtime,
//! addressed by the uuid the applied state gives, until two reads in a row
//! find every document where it was (ADR 0218, section 10).

use oss_format::{MIRROR_TYPES, MirrorDocOrder};
use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::shard::state::STARTED;
use oss_transport::node::DiscoveryNode;
use serde_json::{Map, Value};

use super::allow::allowed;

/// The security plugin's config index.
pub(crate) const CONFIG_INDEX: &str = ".opendistro_security";
/// The largest stored document read; the plugin's own REST API refuses
/// far smaller.
pub(crate) const MAX_DOC_BYTES: usize = 4 << 20;
/// The largest body: every document cut to the allow-list.
pub(crate) const MAX_BODY_BYTES: usize = 16 << 20;
/// How many reads may run before two in a row agree.
const MAX_READS: usize = 5;

/// One stored document, as the primary answered it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stored {
    /// Where it was.
    pub(crate) order: MirrorDocOrder,
    /// `_source`.
    pub(crate) source: Vec<u8>,
}

/// Reads one document of the config index from the node holding its primary.
pub(crate) trait Fetch: Send + Sync {
    /// Document `id` of the config index with `uuid`, from `primary`; `None`
    /// when it holds none.
    ///
    /// # Errors
    ///
    /// The call failed, or the answer was not one.
    fn get(&self, primary: &DiscoveryNode, uuid: &str, id: &str) -> Result<Option<Stored>, String>;
}

/// What one read found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Read {
    /// The stock cluster's uuid.
    pub(crate) cluster_uuid: String,
    /// The config index's uuid.
    pub(crate) index_uuid: String,
    /// The applied state's `(term, version)`.
    pub(crate) state: (u64, u64),
    /// Each type's document order.
    pub(crate) docs: [Option<MirrorDocOrder>; 8],
    /// The body: `{"<type>": {<entries cut to the allow-list>}}`.
    pub(crate) body: Vec<u8>,
}

/// Why nothing was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NotRead {
    /// The state holds no config index, or its primary is not started.
    NoIndex,
    /// A document refused the read, a call failed, or reads never agreed.
    Failed(String),
}

/// Reads the mirror's documents as `state` places them.
///
/// # Errors
///
/// As [`NotRead`] says.
pub(crate) fn read(state: &ClusterState, fetch: &dyn Fetch) -> Result<Read, NotRead> {
    let (uuid, primary) = primary_of(state).ok_or(NotRead::NoIndex)?;
    let mut last: Option<[Option<Stored>; 8]> = None;
    for _ in 0..MAX_READS {
        let mut docs: [Option<Stored>; 8] = Default::default();
        for (slot, kind) in docs.iter_mut().zip(MIRROR_TYPES) {
            *slot = fetch.get(primary, uuid, kind).map_err(NotRead::Failed)?;
        }
        let orders = |d: &[Option<Stored>; 8]| d.each_ref().map(|s| s.as_ref().map(|s| s.order));
        if last.as_ref().is_some_and(|l| orders(l) == orders(&docs)) {
            return finish(state, uuid, docs);
        }
        last = Some(docs);
    }
    Err(NotRead::Failed(format!(
        "the security documents changed across {MAX_READS} reads"
    )))
}

/// The read of `docs`, with the body cut to the allow-list.
fn finish(state: &ClusterState, uuid: &str, docs: [Option<Stored>; 8]) -> Result<Read, NotRead> {
    // ALLOC: one entry a type, at most eight.
    let mut body = Map::new();
    let mut orders = [None; 8];
    for ((order, kind), doc) in orders.iter_mut().zip(MIRROR_TYPES).zip(docs) {
        let Some(doc) = doc else { continue };
        if doc.source.len() > MAX_DOC_BYTES {
            return Err(NotRead::Failed(format!(
                "the {kind} document is over {MAX_DOC_BYTES} bytes"
            )));
        }
        let entries =
            allowed(kind, &doc.source).map_err(|e| NotRead::Failed(format!("{kind}: {e}")))?;
        body.insert(kind.to_owned(), Value::Object(entries));
        *order = Some(doc.order);
    }
    // ALLOC: the body, at most MAX_BODY_BYTES (checked below).
    let body =
        serde_json::to_vec(&Value::Object(body)).map_err(|e| NotRead::Failed(e.to_string()))?;
    if body.len() > MAX_BODY_BYTES {
        return Err(NotRead::Failed(format!(
            "the mirror is over {MAX_BODY_BYTES} bytes"
        )));
    }
    let term = u64::try_from(state.metadata.coordination.term).unwrap_or(0);
    let version = u64::try_from(state.version).unwrap_or(0);
    Ok(Read {
        // ALLOC: two uuids a read.
        cluster_uuid: state.metadata.cluster_uuid.clone(),
        index_uuid: uuid.to_owned(),
        state: (term, version),
        docs: orders,
        body,
    })
}

/// The config index's uuid and the node holding its started primary.
fn primary_of(state: &ClusterState) -> Option<(&str, &DiscoveryNode)> {
    let index = state.routing_table.indices.get(CONFIG_INDEX)?;
    let copy = index
        .shards
        .get(&0)?
        .shards
        .iter()
        .find(|c| c.primary && c.state == STARTED)?;
    let node = state.nodes.nodes.get(copy.current_node_id.as_deref()?)?;
    Some((index.index.uuid.as_str(), node))
}

#[cfg(test)]
#[path = "read_tests.rs"]
mod tests;
