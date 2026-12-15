//! Bounded peer polling for cancellation only. A gateway always checks
//! the access register directly before releasing results.
use super::*;
use std::sync::mpsc::{self, SyncSender};

pub(super) const POLL: u8 = 10;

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

pub(super) fn send(wire: &Channel, peer: &NodeLease, challenge: &[u8]) -> Option<Vec<u8>> {
    // ALLOC: one opcode and a bounded inline registration challenge.
    let mut request = Vec::with_capacity(challenge.len().saturating_add(1));
    request.push(POLL);
    request.extend_from_slice(challenge);
    let mut reply = wire.call(peer, &request).ok()?;
    if reply.len() != request.len().saturating_add(1) || !matches!(reply.last(), Some(0 | 1)) {
        return None;
    }
    reply.remove(0);
    Some(reply)
}

type Job = (Vec<u8>, SyncSender<Vec<u8>>);
pub(in crate::boot) struct Relay(SyncSender<Job>);
impl Relay {
    pub(in crate::boot) fn open(
        store: &LiveStore,
        config: &NodeConfig,
        budget: &oss_mem::MemoryBudget,
    ) -> Option<Self> {
        let seed = config.branch_check_peer.as_deref()?;
        let (wire, peer) = connect(store, seed, config, budget.clone()).ok()?;
        Self::worker(move |challenge| send(&wire, &peer, challenge))
    }

    fn worker(exchange: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + 'static) -> Option<Self> {
        // ALLOC: one bounded mailbox per configured gateway. Never queue
        // an unbounded chain of polls behind a stalled signing key refresh.
        let (tx, rx) = mpsc::sync_channel::<Job>(1);
        std::thread::Builder::new()
            .name("branch-relay".into())
            .spawn(move || {
                while let Ok((challenge, out)) = rx.recv() {
                    let Some(reply) = exchange(&challenge) else {
                        break;
                    };
                    if out.try_send(reply).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self(tx))
    }

    pub(in crate::boot) fn poll(&self, challenge: &[u8]) -> Option<Vec<u8>> {
        // ALLOC: single-use reply mailbox, at most one inline challenge.
        let (out, rx) = mpsc::sync_channel(1);
        self.0.try_send((challenge.to_vec(), out)).ok()?;
        rx.recv_timeout(Duration::from_millis(25)).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_failed_or_blocked_exchange_cannot_supply_a_future_verdict() {
        let down = Relay::worker(|_| None).unwrap();
        assert!(down.poll(b"one").is_none());
        assert!(down.poll(b"two").is_none());
        let (tx, rx) = mpsc::sync_channel(1);
        let stalled = Relay::worker(move |m| {
            rx.recv().ok()?;
            Some(m.to_vec())
        })
        .unwrap();
        assert!(stalled.poll(b"old").is_none());
        tx.send(()).unwrap();
        assert!(stalled.poll(b"new").is_none());
        let healthy = Relay::worker(|m| Some(m.to_vec())).unwrap();
        assert_eq!(healthy.poll(b"now").unwrap(), b"now");
    }
}
