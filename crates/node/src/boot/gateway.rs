//! Stored source identities and exact, independently granted child operations.
use crate::{security_auth::Authenticator, security_state::SecurityState};
use oss_blob::{
    BlobStore,
    branch::live::{Access, LiveStore},
};
use oss_mem::{MemoryBudget, Pool};
use oss_meta::{DeleteMode, DescriptorStore};
use oss_rest::{Authorization, Denial, Method, RequestGate, RequestPermit};
use std::{sync::Arc, time::Duration};

mod fresh;
pub(crate) mod setting;
mod watch;
use watch::Watch;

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

/// How often a busy gateway polls for revocation, and how much it tracks.
#[derive(Clone, Copy)]
pub(super) struct Limits {
    poll: Duration,
    max: usize,
    reuse: Duration,
}

impl Limits {
    fn of(config: &super::NodeConfig) -> Self {
        Self {
            poll: Duration::from_millis(config.branch_poll_millis),
            max: config.branch_max_operations,
            reuse: Duration::from_millis(config.branch_index_reuse_millis),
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
    /// Reads reused while one registration stands.
    fresh: fresh::Fresh,
}
impl Child {
    pub(super) fn new(
        origin: &LiveStore,
        child: &Arc<dyn BlobStore>,
        name: &str,
        bytes: usize,
        budget: &MemoryBudget,
        relay: Option<super::checkpoint::Relay>,
        limits: Limits,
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
            watch: Arc::new(Watch::new(
                relay,
                origin.access().budgeted(budget),
                limits.poll,
                limits.max,
            )),
            name: name.into(),
            state,
            auth,
            source: DescriptorStore::new(store, base, DeleteMode::Tombstone)
                .map_err(|e| e.to_string())?,
            child: DescriptorStore::new(child.clone(), "", DeleteMode::Tombstone)
                .map_err(|e| e.to_string())?,
            budget: budget.clone(),
            bytes,
            fresh: fresh::Fresh::new(limits.reuse),
        })
    }
    /// Reads the security configuration again, and forgets verified
    /// indices unless `held` is the registration they were verified under.
    /// Token deletion takes no policy fence, so the configuration is never
    /// reused between admissions.
    fn renew(&self, held: &Arc<oss_blob::branch::live::Ticket>) {
        self.fresh.enter(held);
        self.state.invalidate();
    }
    /// Checks that `index` is the child's branch of the current source
    /// index, reusing a recent check made under `held`.
    fn checked(
        &self,
        held: &Arc<oss_blob::branch::live::Ticket>,
        index: &str,
    ) -> Result<(), Denial> {
        let now = std::time::Instant::now();
        if !self.fresh.verified(held, index, now) {
            self.concrete(index)?;
            self.fresh.remember(held, index, now);
        }
        Ok(())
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
        self.renew(&held);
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
        self.checked(&held, &index)?;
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
            if !running.active() || !board.accepting().unwrap_or(false) {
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
                Limits::of(config),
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
    fn register(
        &self,
        peer: std::net::SocketAddr,
        wake: oss_edge::OutputWaker,
    ) -> Option<Box<dyn oss_edge::OutputPermit>> {
        let addr = std::net::SocketAddr::new(peer.ip().to_canonical(), peer.port());
        let running = self.watch.track(None, Some(addr), None).ok()?;
        let _ = running.wake.set(wake);
        // ALLOC: one guard per accepted TLS connection, bounded by the edge.
        Some(Box::new(Output(running)))
    }
}

/// A TLS connection's registration: active until cancelled or expired.
#[cfg(feature = "edge")]
struct Output(Arc<watch::Running>);

#[cfg(feature = "edge")]
impl oss_edge::OutputPermit for Output {
    fn active(&self) -> bool {
        self.0.active()
    }
    fn deadline_millis(&self) -> Option<u64> {
        self.0.deadline()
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
