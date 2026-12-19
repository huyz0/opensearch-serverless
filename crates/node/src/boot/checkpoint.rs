//! A CLI coordinator uses one seed lease and its held membership view.
//! A missed participant can cost a retry. Only authenticated replies are
//! evidence, and journal discovery still checks every interval.
mod global;
mod offline;
mod relay;
use super::{
    AuthConfig, Authenticator, BootError, CachedTransportSecrets, LeaseClock, Membership,
    NodeConfig, Registry, SystemClock, TransportSecretStore, cluster,
};
use oss_blob::{
    branch::live::{LiveStore, Partitions, WIDE},
    state::StateStore,
};
use oss_format::{MAX_LEASE_BYTES, NodeLease};
use oss_transport::client::{Client, ClientConfig};
use oss_transport::{
    actions::lease::{MAX_VIEW_LEASES, ViewResponse},
    auth::{identity, sender_of},
    exception::RemoteException,
    server::{Handler, Request},
    stream::{Input, Output},
};
use std::{sync::Arc, time::Duration};

const ACTION: &str = "internal:serverless/branch/passive_checkpoint_v2";
const RESPONSE: &str = "internal:serverless/branch/passive_checkpoint_v2_reply";
const RECIPIENT: &str = "branch/checkpoint";
const WORKERS: usize = 16;
const TIMEOUT: Duration = Duration::from_secs(1);

pub(super) fn capacity(source: Option<&LiveStore>) -> usize {
    if source.and_then(LiveStore::partitions) == Some(Partitions::Wide) {
        MAX_VIEW_LEASES
    } else {
        1024
    }
}

pub(super) fn register(
    registry: &mut Registry,
    source: Option<&LiveStore>,
    membership: &Arc<Membership>,
    auth: &Arc<Authenticator>,
    budget: &oss_mem::MemoryBudget,
) -> Result<(), BootError> {
    if let Some(source) = source.filter(|s| s.partitions() == Some(Partitions::Wide)) {
        registry
            .add(
                ACTION,
                Peer {
                    source: source.clone(),
                    // ALLOC: one server-side decision and pooled peer client per mount.
                    decision: Arc::default(),
                    wire: Arc::new(Channel {
                        client: Client::new(ClientConfig::default(), budget.clone()),
                        auth: auth.clone(),
                    }),
                    membership: membership.clone(),
                    auth: auth.clone(),
                    budget: budget.clone(),
                },
            )
            .map_err(cluster)?;
    }
    Ok(())
}

struct Peer {
    decision: Arc<global::Decision>,
    wire: Arc<Channel>,
    budget: oss_mem::MemoryBudget,
    source: LiveStore,
    membership: Arc<Membership>,
    auth: Arc<Authenticator>,
}

fn unavailable() -> RemoteException {
    RemoteException::status("checkpoint unavailable", "SERVICE_UNAVAILABLE")
}

impl Peer {
    fn roster(&self) -> Result<Vec<u8>, RemoteException> {
        let members = self.membership.current();
        if members.len() > MAX_VIEW_LEASES {
            return Err(unavailable());
        }
        let mut view = ViewResponse::default();
        for member in members.iter().filter(|m| !m.revoked) {
            let mut buf = [0; MAX_LEASE_BYTES];
            let n = member.write(&mut buf).map_err(|_| unavailable())?;
            // ALLOC: one bounded lease for each of MAX_VIEW_LEASES members.
            view.live.push(buf[..n].to_vec());
        }
        // ALLOC: one encoded view bounded by the wire member and lease limits.
        let mut body = Vec::new();
        view.write(&mut Output::new(
            &mut body,
            MAX_VIEW_LEASES * (MAX_LEASE_BYTES + 8) + 32,
        ))
        .map_err(|_| unavailable())?;
        Ok(body)
    }
}
impl Handler for Peer {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let reserve = if request.message.is_empty() {
            32 << 20
        } else {
            256 << 10
        };
        let _held = self
            .budget
            .try_reserve(oss_mem::Pool::RequestBodies, reserve)
            .map_err(|_| unavailable())?;
        let body = if request.message.is_empty() {
            self.roster()?
        } else if request.message[0] >= global::BEGIN {
            self.global(request.message)?
        } else {
            self.source
                .checkpoint_message(request.message)
                .map_err(|_| unavailable())?
        };
        let recipient = request
            .variable
            .header(oss_transport::auth::MAC_HEADER)
            .and_then(sender_of)
            .ok_or_else(unavailable)?;
        let signature = self
            .auth
            .sign(RESPONSE, &body, recipient, &[])
            .ok_or_else(unavailable)?;
        out.string(&signature)
            .and_then(|_| out.string_map(&oss_obs::context::outgoing_headers()))
            .and_then(|_| out.bytes_reference(&body))
            .map_err(|_| unavailable())
    }
}

pub(super) struct Fleet {
    wire: Channel,
    peers: Vec<NodeLease>,
    _reservation: oss_mem::Reservation,
}

struct Channel {
    client: Client,
    auth: Arc<Authenticator>,
}
impl Channel {
    fn call(&self, lease: &NodeLease, msg: &[u8]) -> Result<Vec<u8>, String> {
        use oss_transport::{
            auth::MAC_HEADER,
            client::{Call, PeerId},
        };
        let peer = PeerId {
            address: lease
                .address
                .parse()
                .map_err(|_| "invalid checkpoint peer address")?,
            // ALLOC: one ephemeral identifier from a bounded lease.
            ephemeral_id: Some(lease.ephemeral_id.clone()),
            zone: lease.zone().map(std::sync::Arc::from),
        };
        let recipient = identity(&lease.node_id, &lease.ephemeral_id);
        let signature = self
            .auth
            .sign(ACTION, msg, &recipient, &[])
            .ok_or("cannot sign checkpoint request")?;
        // ALLOC: one authentication header per active call.
        let headers = [(MAC_HEADER.to_owned(), signature)];
        let request = Call {
            action: ACTION,
            headers: &headers,
            compress: false,
            deadline: std::time::Instant::now()
                .checked_add(if matches!(msg.first(), Some(&global::READ)) {
                    Duration::from_millis(50)
                } else {
                    TIMEOUT
                })
                .ok_or("invalid deadline")?,
        };
        let reply = self
            .client
            .call(&peer, request, |out| out.bytes(msg))
            .map_err(|e| format!("checkpoint peer call failed {e:?}"))?;
        let mut input = Input::new(reply.message());
        let mac = input
            .string("checkpoint signature")
            .map_err(|e| e.to_string())?;
        let headers = input
            .string_map("checkpoint context")
            .map_err(|e| e.to_string())?;
        let body = input
            .bytes_reference("checkpoint reply")
            .map_err(|e| e.to_string())?;
        if input.remaining() != 0
            || sender_of(&mac) != Some(&recipient)
            || (!msg.is_empty()
                && (!body.starts_with(msg) || body.len() > MAX_LEASE_BYTES + 49 + WIDE * 18))
        {
            return Err("mismatched checkpoint response".into());
        }
        self.auth
            .verify(RESPONSE, body, Some(&mac), &headers)
            .map_err(|_| "checkpoint response authentication failed")?;
        // ALLOC: one bounded membership view or sparse reply per worker.
        Ok(body.to_vec())
    }
}

impl Fleet {
    pub(super) fn connect(
        store: &LiveStore,
        seed: &str,
        env: &impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let config = NodeConfig::from_lookup(|k| {
            if k == "OSS_NODE_ID" {
                Some("branch".into())
            } else {
                env(k)
            }
        })?;
        let leases = offline::bucket_leases(store);
        Self::connect_config(store, leases.as_ref(), seed, &config)
    }

    pub(super) fn connect_config(
        store: &LiveStore,
        leases: &dyn StateStore,
        seed: &str,
        config: &NodeConfig,
    ) -> Result<Self, String> {
        let budget = oss_mem::MemoryBudget::new(&config.budget().map_err(|e| e.to_string())?);
        let reservation = budget
            .try_reserve(oss_mem::Pool::RequestBodies, 32 << 20)
            .map_err(|e| e.to_string())?;
        let (wire, lease) = relay::connect((store, leases), seed, config, budget)?;
        let reply = wire.call(&lease, &[])?;
        let view = ViewResponse::read(&mut Input::new(&reply)).map_err(|e| e.to_string())?;
        // ALLOC: one validated lease per live member, capped at MAX_VIEW_LEASES.
        let mut peers = vec![lease];
        for bytes in view.live {
            let m = NodeLease::parse(&bytes).map_err(|e| e.to_string())?;
            if m.node_id != seed && !m.revoked {
                peers.push(m);
            }
        }
        if peers.len() > MAX_VIEW_LEASES {
            return Err("checkpoint view too large".into());
        }
        Ok(Self {
            wire,
            peers,
            _reservation: reservation,
        })
    }

    pub(super) fn exchange(&self, msg: &[u8], answer: &mut dyn FnMut(&[u8])) {
        // A fixed number of in-flight calls and replies, independent of fleet size.
        use std::sync::atomic::{AtomicUsize, Ordering};
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            let (tx, rx) = std::sync::mpsc::sync_channel(WORKERS);
            let next = &next;
            for _ in 0..self.peers.len().min(WORKERS) {
                let tx = tx.clone();
                let _ = std::thread::Builder::new().spawn_scoped(scope, move || {
                    while let Some(peer) = self.peers.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if let Ok(reply) = self.wire.call(peer, msg)
                            && tx.send(reply).is_err()
                        {
                            return;
                        }
                    }
                });
            }
            drop(tx);
            for reply in rx {
                answer(&reply)
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boot::{TransportServer, transport::describe};
    use crate::meta_registers::MetaRegisters;
    use oss_blob::BlobStore;
    use oss_blob::{Emulator, SwapOutcome};
    use oss_cluster::LeaseConfig;
    use oss_mem::{BudgetConfig, MemoryBudget, Pool};
    use oss_transport::server::ServerConfig as TransportConfig;

    #[test]
    fn branch_checkpoint_proves_the_first_new_slot_over_two_signed_connections() {
        signed_connections(false)
    }
    #[test]
    fn branch_global_orders_two_signed_connections() {
        signed_connections(true)
    }
    fn signed_connections(global: bool) {
        let backing = Arc::new(Emulator::new(64 << 20, 3));
        if global {
            LiveStore::initialize_logical(&*backing, "main/").unwrap()
        } else {
            LiveStore::initialize_wide(&*backing, "main/").unwrap();
        }
        let open = || LiveStore::open(backing.clone(), "main/").unwrap();
        let coordinator = open();
        assert_eq!(capacity(Some(&coordinator)), 4096);
        assert_eq!(capacity(None), 1024);
        let server = |id: &str| {
            let source = open();
            let store: Arc<dyn BlobStore> = Arc::new(source.clone());
            let clock: Arc<dyn LeaseClock> = Arc::new(SystemClock);
            let m = Arc::new(
                Membership::new(
                    store.clone(),
                    "main/",
                    clock.clone(),
                    LeaseConfig {
                        max_members: capacity(Some(&source)),
                        ttl_millis: 60_000,
                        conditional_deletes: false,
                    },
                )
                .unwrap(),
            );
            let secrets = TransportSecretStore::new(store, "main/", clock.clone()).unwrap();
            let auth = Arc::new(Authenticator::new(
                AuthConfig {
                    identity: identity(id, "process"),
                    window_millis: 60_000,
                    replay_capacity: 64,
                },
                Arc::new(CachedTransportSecrets::new(secrets, 60_000)),
                Arc::new(move || clock.now_millis()),
            ));
            let mut registry = Registry::new(auth.clone());
            let addr = "127.0.0.1:0".parse().unwrap();
            let budget = MemoryBudget::new(
                &BudgetConfig::new(96 << 20)
                    .with_pool(Pool::RequestBodies, 32 << 20)
                    .unwrap()
                    .with_pool(Pool::Transport, 64 << 20)
                    .unwrap(),
            );
            register(&mut registry, Some(&source), &m, &auth, &budget).unwrap();
            let server = TransportServer::bind(
                addr,
                TransportConfig::new(describe(id, "process", addr), "cluster", 4),
                budget,
                registry.into_handlers(),
            )
            .unwrap();
            m.renew(&NodeLease::new(
                id,
                "process",
                &server.address().to_string(),
                0,
            ))
            .unwrap();
            (source, m, server)
        };
        let (a, m, _one) = server("one");
        let (b, _m, _two) = server("two");
        m.refresh().unwrap();
        let env = |k: &str| match k {
            "OSS_STORE" => Some("fs".to_owned()),
            "OSS_FS_ROOT" => Some(".".to_owned()),
            _ => None,
        };
        assert!(Fleet::connect(&coordinator, "absent", &env).is_err());
        let fleet = Fleet::connect(&coordinator, "one", &env).unwrap();
        assert_eq!(fleet.peers.len(), 2);
        let writers = [a, b];
        let keys = ["main/indices/logs", "main/indices/orders"];
        let mut gens = [0; 2];
        for (i, p) in writers.iter().enumerate() {
            let SwapOutcome::Applied(g) = p.create_register(keys[i], b"old").unwrap() else {
                panic!()
            };
            gens[i] = g;
        }
        if global {
            use oss_blob::branch::live::CutStep;
            coordinator
                .fork_global(
                    "cut",
                    None,
                    |_| panic!(),
                    |step, id, reply| {
                        fleet.global(step, id, reply)?;
                        if matches!(step, CutStep::Arm | CutStep::Flip) {
                            let value = if step == CutStep::Arm {
                                b"gap".as_slice()
                            } else {
                                b"after".as_slice()
                            };
                            for (i, p) in writers.iter().enumerate() {
                                let start = backing.meter().total();
                                let SwapOutcome::Applied(g) =
                                    p.swap_register(keys[i], gens[i], value)?
                                else {
                                    panic!()
                                };
                                gens[i] = g;
                                assert_eq!(backing.meter().total().checked_sub(start).unwrap(), 1);
                            }
                        }
                        Ok(())
                    },
                )
                .unwrap();
        } else {
            coordinator
                .fork_with_peers(
                    "cut",
                    None,
                    |_| panic!(),
                    |msg, answer| {
                        let mut count = 0usize;
                        fleet.exchange(msg, &mut |response| {
                            answer(response);
                            count = count.checked_add(1).unwrap();
                        });
                        assert_eq!(count, 2);
                        if msg[0] == 2 {
                            for (i, p) in writers.iter().enumerate() {
                                assert!(matches!(
                                    p.swap_register(keys[i], gens[i], b"after").unwrap(),
                                    SwapOutcome::Applied(_)
                                ));
                            }
                        }
                    },
                )
                .unwrap();
        }
        let cut = open().mount("cut").unwrap();
        for k in keys {
            let mut buf = [0; 16];
            let r = cut.read_register(&k[5..], &mut buf).unwrap().unwrap();
            assert_eq!(&buf[..r.len], if global { b"gap" } else { b"old" });
        }
    }

    #[test]
    fn the_seed_lease_is_read_where_the_source_keeps_its_leases() {
        use oss_blob::state::MemState;
        let backing = Arc::new(Emulator::new(16 << 20, 3));
        LiveStore::initialize_wide(&*backing, "main/").unwrap();
        let source = LiveStore::open(backing, "main/").unwrap();
        let config = NodeConfig::from_lookup(|k| match k {
            "OSS_STORE" => Some("fs".into()),
            "OSS_FS_ROOT" => Some(".".into()),
            "OSS_NODE_ID" => Some("branch".into()),
            _ => None,
        })
        .unwrap();
        let budget = || MemoryBudget::new(&config.budget().unwrap());
        let held: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
        let lease = NodeLease::new("one", "process", "127.0.0.1:1", 0);
        let mut buf = vec![0u8; MAX_LEASE_BYTES];
        let len = lease.write(&mut buf).unwrap();
        let key = oss_format::lease_key(source.base(), "one").unwrap();
        held.create(&key, &buf[..len]).unwrap();
        let (_, found) =
            relay::connect((&source, held.as_ref()), "one", &config, budget()).unwrap();
        assert_eq!(found.node_id, "one");
        let shared: Arc<dyn BlobStore> = Arc::new(source.clone());
        let bucket = MetaRegisters::default().lease_state(&shared);
        let missing = relay::connect((&source, bucket.as_ref()), "one", &config, budget());
        assert!(missing.is_err(), "the bucket holds no lease for the seed");
    }
}
