//! The node's view of its edge certificates: made before the node is assembled, so the routes
//! hold it, answering other nodes' calls at once, and filled once the edge has loaded its
//! material ([ADR 0145](../../../../docs/adr/0145-certificate-info-reload-and-upgrade-check.md)).

use std::sync::Arc;

use oss_cluster::lease::Membership;
use oss_transport::actions::security_certs::CERTS_ACTION;
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;

use super::BootError;
use super::support::Held;
use crate::security_certs::{CertForwarder, Certificates, CertsHandler};

/// The view, its handler registered and its calls sent over `client`, signed by `auth`, to the
/// nodes `membership` holds leases for.
pub(super) fn register(
    registry: &mut crate::handlers::Registry,
    config: &super::NodeConfig,
    (client, auth, membership): (&Arc<Client>, &Arc<Authenticator>, &Arc<Membership>),
) -> Result<Arc<Certificates>, BootError> {
    let certs = Arc::new(Certificates::new(&config.node_id, &config.cluster));
    certs.set_forward(Arc::new(CertForwarder::new(
        Arc::clone(client),
        Arc::clone(auth),
        Held(Arc::clone(membership)),
    )));
    registry
        .add(CERTS_ACTION, CertsHandler(Arc::clone(&certs)))
        .map_err(|e| BootError::Cluster(e.to_string()))?;
    Ok(certs)
}
