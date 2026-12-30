//! The security config mirror's writer on a member: one designated member
//! reads the stock cluster's security documents and publishes them, cut to an
//! allow-list, for route nodes to evaluate (ADR 0218, section 10).

mod allow;
mod publish;
mod read;
mod run;

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_stock_cluster_state::ClusterState;
use oss_transport::client::Client;

pub(crate) use run::{MIRROR_ATTRIBUTE, Nudge};

/// Starts member `local`'s mirror writer over `store` under the stock
/// `base`, reading Java over `client` as the state `applied` gives, woken by
/// `nudge`.
///
/// # Errors
///
/// The thread could not start, or one was started already.
pub(crate) fn start(
    (store, base): (Arc<dyn BlobStore>, &str),
    client: &Arc<Client>,
    local: &str,
    applied: Arc<dyn Fn() -> Option<Arc<ClusterState>> + Send + Sync>,
    nudge: &Nudge,
) -> Result<(), String> {
    run::Mirror {
        // ALLOC: the node id, once.
        local: local.to_owned(),
        applied,
        fetch: Box::new(run::OverTransport(Arc::clone(client))),
        publisher: publish::Publisher::new(store, base),
    }
    .start(nudge)
}
