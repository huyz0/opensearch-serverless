//! A signed channel to a source peer for checkpoint calls.
use super::*;

pub(super) fn connect(
    store: &LiveStore,
    seed: &str,
    config: &NodeConfig,
    budget: oss_mem::MemoryBudget,
) -> Result<(Channel, NodeLease), String> {
    let mut buf = [0; MAX_LEASE_BYTES];
    let base = store.base();
    let key = oss_format::lease_key(base, seed).map_err(|e| e.to_string())?;
    let r = store
        .read_register(&key, &mut buf)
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
            replay_capacity: super::super::REPLAY_CAPACITY,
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
