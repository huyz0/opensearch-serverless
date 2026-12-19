//! A signed channel to a source peer for checkpoint calls.
use super::*;

/// The seed's lease is read in `leases`, the home the source keeps its
/// leases in.
pub(super) fn connect(
    (store, leases): (&LiveStore, &dyn StateStore),
    seed: &str,
    config: &NodeConfig,
    budget: oss_mem::MemoryBudget,
) -> Result<(Channel, NodeLease), String> {
    let mut buf = [0; MAX_LEASE_BYTES];
    let base = store.base();
    let key = oss_format::lease_key(base, seed).map_err(|e| e.to_string())?;
    let r = leases
        .read(&key, &mut buf)
        .map_err(|e| e.to_string())?
        .ok_or("checkpoint seed missing")?;
    let lease = NodeLease::parse(&buf[..r.len]).map_err(|e| e.to_string())?;
    if lease.node_id != seed || lease.revoked {
        return Err("invalid checkpoint seed".into());
    }
    let clock: Arc<dyn LeaseClock> = Arc::new(SystemClock);
    // ALLOC: one shared catalog handle for signed calls.
    let secrets = TransportSecretStore::new(Arc::new(store.clone()), base, clock.clone())
        .map_err(|e| e.to_string())?;
    let ttl = config.lease_ttl_millis;
    let auth = Authenticator::new(
        AuthConfig {
            identity: RECIPIENT.into(),
            window_millis: ttl,
            replay_capacity: config.replay_capacity,
        },
        Arc::new(CachedTransportSecrets::new(secrets, ttl)),
        Arc::new(move || clock.now_millis()),
    );
    let wire = Channel {
        client: Client::new(ClientConfig::default(), budget),
        auth: Arc::new(auth),
    };

    Ok((wire, lease))
}
