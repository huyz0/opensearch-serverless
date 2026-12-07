//! The node's view of its edge certificates: made before the node is assembled, so the routes
//! hold it, answering other nodes' calls at once, and filled once the edge has loaded its
//! material ([ADR 0145](../../../../docs/adr/0145-certificate-info-reload-and-upgrade-check.md)).

use std::sync::Arc;

use oss_cluster::SystemClock;
use oss_cluster::lease::Membership;
use oss_mem::MemoryBudget;
use oss_transport::actions::security_certs::CERTS_ACTION;
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;

use super::BootError;
use super::support::Held;
use crate::security_certs::{CertForwarder, Certificates, CertsHandler};

/// The transport client, signer and leases the view sends its calls with.
type Wiring<'a> = (&'a Arc<Client>, &'a Arc<Authenticator>, &'a Arc<Membership>);

/// The view, its handler registered, a listing reserving from `budget`, and its calls sent over
/// the client, signed, to the live nodes the membership holds leases for.
pub(super) fn register(
    registry: &mut crate::handlers::Registry,
    config: &super::NodeConfig,
    budget: &MemoryBudget,
    (client, auth, membership): Wiring<'_>,
) -> Result<Arc<Certificates>, BootError> {
    let certs = Arc::new(
        Certificates::new(&config.node_id, &config.cluster).with_budget(budget.clone()),
    );
    certs.set_forward(Arc::new(CertForwarder::new(
        Arc::clone(client),
        Arc::clone(auth),
        Held(Arc::clone(membership)),
        // The clock the node's leases are stamped by.
        Arc::new(SystemClock),
    )));
    registry
        .add(CERTS_ACTION, CertsHandler(Arc::clone(&certs)))
        .map_err(|e| BootError::Cluster(e.to_string()))?;
    Ok(certs)
}
