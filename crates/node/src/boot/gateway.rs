//! Stored source identities and exact, independently granted child operations.
use crate::{security_auth::Authenticator, security_state::SecurityState};
use oss_blob::{
    BlobStore,
    branch::live::{Access, LiveStore},
};
use oss_mem::{MemoryBudget, Pool};
use oss_meta::{DeleteMode, DescriptorStore};
use oss_rest::{Authorization, Denial, Method, RequestGate, RequestPermit, peer::Peer};
use std::{
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

fn denial(status: u16) -> Denial {
    Denial {
        status,
        content_type: "text/plain",
        // ALLOC: fixed deployment refusal.
        body: "Branch policy unavailable or access denied".into(),
        challenge: None,
    }
}

pub(super) struct Source(pub(super) Access);
impl RequestGate for Source {
    fn enter(
        &self,
        req: &Authorization<'_>,
        _: Option<&str>,
    ) -> Result<Option<RequestPermit>, Denial> {
        let pattern = req.pattern();
        if matches!(req.method(), Some(Method::Get | Method::Head))
            || !(pattern.contains("_security")
                || pattern.contains("_securityadmin")
                || pattern.contains("_cluster/settings")
                || pattern.contains("_opendistro/_security"))
        {
            return Ok(None);
        }
        let held = self
            .0
            .fence(Duration::from_secs(10))
            .map_err(|_| denial(503))?;
        // ALLOC: one policy fence held through the handler and response.
        Ok(Some(Box::new(move || held.policy_current())))
    }
}

struct Running {
    endpoint: Option<std::net::SocketAddr>,
    buffered: std::sync::OnceLock<Arc<oss_blob::branch::live::Ticket>>,
    peer: Option<Peer>,
    expires: AtomicU64,
    cancelled: AtomicBool,
}
impl Running {
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(peer) = &self.peer {
            peer.cancel();
        }
    }
    fn expired(&self) -> bool {
        let end = self.expires.load(Ordering::Acquire);
        end != u64::MAX && crate::security_audit::wall_millis() >= end
    }
}

struct Watch {
    relay: Option<super::checkpoint::Relay>,
    access: Access,
    running: Mutex<Vec<Weak<Running>>>,
}
impl Watch {
    fn track(
        self: &Arc<Self>,
        peer: Option<Peer>,
        endpoint: Option<std::net::SocketAddr>,
        expires: Option<u64>,
    ) -> Result<Arc<Running>, Denial> {
        let mut list = self.running.lock().map_err(|_| denial(503))?;
        let start = list.is_empty();
        if list.len() >= 256 {
            list.retain(|entry| entry.strong_count() != 0);
            let same = list
                .iter()
                .filter_map(Weak::upgrade)
                .filter(|r| r.endpoint.is_some() == endpoint.is_some())
                .count();
            if same >= 256 {
                return Err(denial(503));
            }
        }
        if let Some(addr) = endpoint
            && list
                .iter()
                .filter_map(Weak::upgrade)
                .any(|r| r.endpoint == Some(addr))
        {
            return Err(denial(503));
        }
        if start {
            let watch = self.clone();
            std::thread::Builder::new()
                .name("branch-cancellation".into())
                .spawn(move || watch.poll())
                .map_err(|_| denial(503))?;
        }
        // ALLOC: one connection reference per admitted worker, capped at 256 per kind.
        let active = Arc::new(Running {
            peer,
            endpoint,
            buffered: std::sync::OnceLock::new(),
            expires: AtomicU64::new(expires.unwrap_or(u64::MAX)),
            cancelled: AtomicBool::new(false),
        });
        list.push(Arc::downgrade(&active));
        Ok(active)
    }
    // Only the authenticated preface can bind output to a TLS socket.
    fn bind(
        &self,
        addr: std::net::SocketAddr,
        expires: Option<u64>,
        ticket: &Arc<oss_blob::branch::live::Ticket>,
    ) -> Result<(), Denial> {
        let list = self.running.lock().map_err(|_| denial(503))?;
        let output = list
            .iter()
            .filter_map(Weak::upgrade)
            .find(|r| r.endpoint == Some(addr))
            .ok_or_else(|| denial(503))?;
        drop(list);
        if let Some(end) = expires {
            output.expires.fetch_min(end, Ordering::AcqRel);
        }
        let registered = output.buffered.get_or_init(|| ticket.clone());
        if !Arc::ptr_eq(registered, ticket)
            || output.cancelled.load(Ordering::Acquire)
            || output.expired()
        {
            return Err(denial(503));
        }
        Ok(())
    }
    fn poll(&self) {
        let period = Duration::from_millis(50);
        // Leave room for a first peer timeout within the usual poll period.
        let mut delay = if self.relay.is_some() {
            Duration::from_millis(25)
        } else {
            period
        };
        loop {
            std::thread::sleep(delay);
            delay = period;
            let Ok(mut list) = self.running.lock() else {
                return;
            };
            list.retain(|entry| entry.strong_count() != 0);
            if list.is_empty() {
                return;
            }
            // ALLOC: capture at most 512 weak references before the remote read.
            let mut snapshot = list.clone();
            drop(list);
            snapshot.retain(|entry| {
                entry
                    .upgrade()
                    .is_some_and(|r| r.peer.is_some() || r.buffered.get().is_some())
            });
            if snapshot.is_empty() {
                continue;
            }
            let started = std::time::Instant::now();
            let open = match &self.relay {
                Some(peer) => self.access.poll_via(|msg| peer.poll(msg)),
                None => self.access.accepting(),
            }
            .unwrap_or(false);
            if self.relay.is_some() {
                delay = period.saturating_sub(started.elapsed().min(Duration::from_millis(25)));
            }
            for request in snapshot.iter().filter_map(Weak::upgrade) {
                if !open || request.expired() {
                    request.cancel();
                }
            }
        }
    }
}

pub(super) struct Child {
    watch: Arc<Watch>,
    name: String,
    state: Arc<SecurityState>,
    auth: Authenticator,
    source: DescriptorStore,
    child: DescriptorStore,
    budget: MemoryBudget,
    bytes: usize,
}
impl Child {
    pub(super) fn new(
        origin: &LiveStore,
        child: &Arc<dyn BlobStore>,
        name: &str,
        bytes: usize,
        budget: &MemoryBudget,
        relay: Option<super::checkpoint::Relay>,
    ) -> Result<Self, String> {
        let base = origin.base();
        // ALLOC: shared source view and security snapshot per mounted gateway.
        let store: Arc<dyn BlobStore> = Arc::new(origin.clone());
        let clock: crate::security_state::Clock = Arc::new(crate::clock::monotonic_millis);
        // Static child administrators are not identities in the source directory.
        let state = Arc::new(
            SecurityState::new(
                &store,
                base,
                bytes,
                1000,
                (String::new(), String::new()),
                budget,
                clock.clone(),
            )?
            .with_stored_config(&store, base, budget)?,
        );
        let auth = Authenticator::new(state.clone(), clock);
        Ok(Self {
            // ALLOC: bounded list shared by all active gateway workers.
            watch: Arc::new(Watch {
                relay,
                access: origin.access().budgeted(budget),
                running: Mutex::new(Vec::with_capacity(512)),
            }),
            name: name.into(),
            state,
            auth,
            source: DescriptorStore::new(store, base, DeleteMode::Tombstone)
                .map_err(|e| e.to_string())?,
            child: DescriptorStore::new(child.clone(), "", DeleteMode::Tombstone)
                .map_err(|e| e.to_string())?,
            budget: budget.clone(),
            bytes,
        })
    }
    fn concrete(&self, index: &str) -> Result<(), Denial> {
        let _reservation = self
            .budget
            .try_reserve(Pool::RequestBodies, self.bytes.saturating_mul(2))
            .map_err(|_| denial(503))?;
        // ALLOC: two descriptor buffers reserved above.
        let mut left = vec![0; self.bytes];
        let mut right = vec![0; self.bytes];
        let a = self
            .source
            .get(index, &mut left)
            .map_err(|_| denial(503))?
            .ok_or_else(|| denial(403))?;
        let b = self
            .child
            .get(index, &mut right)
            .map_err(|_| denial(503))?
            .ok_or_else(|| denial(403))?;
        if a.name != index
            || b.name != index
            || a.uuid != b.uuid
            || a.bucket.is_some()
            || b.bucket.is_some()
        {
            return Err(denial(403));
        }
        Ok(())
    }
}

fn operation(pattern: &str, method: Option<Method>) -> Option<bool> {
    use Method::{Delete, Get, Head, Post, Put};
    match (pattern, method?) {
        ("/{index}/_search" | "/{index}/_count", Get | Post)
        | ("/{index}/_doc/{id}", Get | Head) => Some(false),
        ("/{index}/_doc/{id}", Post | Put | Delete)
        | ("/{index}/_doc", Post)
        | ("/{index}/_create/{id}", Put | Post) => Some(true),
        _ => None,
    }
}

impl oss_rest::Guard for Child {
    fn admit(&self, req: &oss_rest::Admission<'_>) -> oss_rest::Verdict {
        self.state.invalidate();
        match self.auth.admit_identity(req.authorization()) {
            Ok(user) => oss_rest::Verdict::Allow(Some(user)),
            Err(_) => oss_rest::Verdict::Deny(denial(401)),
        }
    }
}

impl RequestGate for Child {
    fn enter(
        &self,
        req: &Authorization<'_>,
        header: Option<&str>,
    ) -> Result<Option<RequestPermit>, Denial> {
        let forbidden = || denial(403);
        let write = operation(req.pattern(), req.method()).ok_or_else(forbidden)?;
        let index = req.path_param("index").flatten().ok_or_else(forbidden)?;
        let identity = req.identity().ok_or_else(forbidden)?;
        let user = identity.name();
        let token = user.strip_prefix("api_token:");
        if index.starts_with(['.', '_']) || token.is_some() != identity.token_roles().is_some() {
            return Err(forbidden());
        }
        let board = self.watch.access.clone();
        let held = board.enter(&self.name, &index, user, write).map_err(|e| {
            denial(
                if matches!(
                    e,
                    oss_blob::BlobError::NotFound | oss_blob::BlobError::InvalidArgument(_)
                ) {
                    403
                } else {
                    503
                },
            )
        })?;
        self.state.invalidate();
        let source = self.auth.admit_identity(header).map_err(|_| forbidden())?;
        if source.name() != user || source.token_roles() != identity.token_roles() {
            return Err(forbidden());
        }
        let config = self.state.config().map_err(|_| denial(503))?;
        let expires = match token {
            Some(id) => config.api_token(id).ok_or_else(forbidden)?.expires,
            None => None,
        };
        let action = if !write && req.pattern() == "/{index}/_doc/{id}" {
            "indices:data/read/get"
        } else {
            "indices:data/read/search"
        };
        let scope = config
            .index_scope(crate::security_who::who(&source), action, &[index.as_ref()])
            .ok_or_else(forbidden)?;
        // Only the search and count handlers apply the full live security
        // scope. Refuse restricted mutations and document reads.
        let filtered = scope.query.is_some()
            || !scope.include.is_empty()
            || !scope.hidden.is_empty()
            || !scope.masked.is_empty();
        if filtered && !matches!(req.pattern(), "/{index}/_search" | "/{index}/_count") {
            return Err(forbidden());
        }
        self.concrete(&index)?;
        let running = self.watch.track(
            Some(oss_rest::peer::current().ok_or_else(|| denial(503))?),
            None,
            expires,
        )?;
        if let Some(addr) = req.edge_peer() {
            self.watch.bind(addr, expires, &held)?;
        }
        // ALLOC: one operation guard per admitted request.
        Ok(Some(Box::new(move || {
            let _ = &held;
            if running.cancelled.load(Ordering::Acquire)
                || running.expired()
                || !board.accepting().unwrap_or(false)
            {
                running.cancel();
                return false;
            }
            true
        })))
    }
}

pub(super) fn prepare(
    assembly: &mut crate::assemble::Config,
    mount: &super::branch::Mount,
    config: &super::NodeConfig,
    budget: &MemoryBudget,
) -> Result<Option<Arc<Child>>, super::BootError> {
    use super::{BootError, StoreChoice};
    if let Some(origin) = &mount.origin
        && mount.child.as_ref().is_some_and(|v| v.managed())
    {
        if config.edge.enabled()
            && (!config.security
                || !config.http.ip().is_loopback()
                || config.edge.h2c.is_some()
                || config.edge.h3.is_some()
                || config.edge.grpc.is_some())
        {
            return Err(BootError::Config(
                "managed front requires security, a loopback upstream and only the TLS listener"
                    .into(),
            ));
        }
        if config.security {
            let gate = Child::new(
                origin,
                &mount.store,
                config
                    .branch
                    .as_deref()
                    .ok_or_else(|| BootError::Config("missing branch name".into()))?,
                assembly.pit_buffer_bytes,
                budget,
                super::checkpoint::Relay::open(origin, config, budget),
            )
            .map_err(BootError::Config)?;
            // ALLOC: one policy shared by the branch HTTP workers.
            assembly.branch_reads = Some(crate::security_state::BranchReads(gate.state.clone()));
            return Ok(Some(Arc::new(gate)));
        } else if !matches!(config.store, StoreChoice::Fs { .. }) || !config.http.ip().is_loopback()
        {
            return Err(BootError::Config(
                "managed branches require security".into(),
            ));
        }
    }
    Ok(None)
}
pub(super) fn install(
    router: &mut oss_rest::Router,
    mount: &super::branch::Mount,
    config: &super::NodeConfig,
    gate: Option<Arc<Child>>,
    budget: &MemoryBudget,
) {
    if let Some(gate) = gate {
        router.set_deployment_policy(gate);
    }
    if let Some(catalog) = mount.collector.as_ref()
        && (config.security || catalog.is_supervised())
    {
        // ALLOC: one source policy barrier per server.
        router.set_request_gate(Arc::new(Source(catalog.access().budgeted(budget))));
    }
    if let Some(child) = mount.child.as_ref().filter(|v| v.managed()) {
        let child = child.clone();
        // ALLOC: one callback per mounted branch router.
        router.set_serving_check(Arc::new(move || child.serving()));
    }
}

#[cfg(feature = "edge")]
impl oss_edge::OutputGate for Child {
    fn register(&self, peer: std::net::SocketAddr) -> Option<oss_edge::OutputPermit> {
        let addr = std::net::SocketAddr::new(peer.ip().to_canonical(), peer.port());
        let running = self.watch.track(None, Some(addr), None).ok()?;
        // ALLOC: one guard per accepted TLS connection, bounded by the edge.
        Some(Box::new(move || {
            !running.cancelled.load(Ordering::Acquire) && !running.expired()
        }))
    }
}
#[cfg(feature = "edge")]
impl std::fmt::Debug for Child {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BranchGateway")
    }
}

#[cfg(test)]
#[path = "gateway_tests.rs"]
mod tests;
