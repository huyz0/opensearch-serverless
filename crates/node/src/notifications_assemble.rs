//! The notifications routes and the in-process sender a node assembles,
//! serving and sending while `serverless.notifications.enabled` is on (it is
//! by default).

use std::sync::Arc;
use std::time::Duration;

use oss_blob::BlobStore;
use oss_mem::MemoryBudget;
use oss_rest::Router;

use crate::assemble::{AssembleError, Config};
use crate::notifications_route::{
    Accounts, Deliverer, EgressPolicy, Limits, NotificationsService, Notifier, Senders, routes,
    system_lookup,
};

/// How long a node keeps a channel config before it checks the set again.
const CACHE_TTL: Duration = Duration::from_secs(30);

/// Registers the notifications routes on `router` and builds the sender the
/// alerting and ISM plugins call. Both use one deliverer, so one egress
/// policy and one bound on concurrent sends. While notifications are off the
/// routes are absent and a send is a failed delivery.
pub(crate) fn mount(
    router: Router,
    config: &Config,
    store: &Arc<dyn BlobStore>,
    budget: &MemoryBudget,
) -> Result<(Router, Option<Arc<Notifier>>), AssembleError> {
    let deliverer = Arc::new(Deliverer::new(
        system_lookup(),
        EgressPolicy::from_env(),
        Limits::default(),
    ));
    let accounts = Accounts::from_env().map_err(|e| AssembleError::Store(e.to_string()))?;
    let senders = Arc::new(Senders::new(deliverer, accounts));
    let service = NotificationsService::new(store, &config.base, config.pit_buffer_bytes)
        .with_senders(Arc::clone(&senders));
    let gate = Arc::clone(&config.live.notifications);
    let router = router
        .gated(Some(Arc::clone(&gate)))
        .mount_for("notifications", |router| routes(router, &Arc::new(service)))
        .map_err(AssembleError::Route)?
        .gated(None);
    let notifier = Arc::new(
        Notifier::new(store, &config.base, budget.clone(), senders, CACHE_TTL).with_gate(gate),
    );
    Ok((router, Some(notifier)))
}
