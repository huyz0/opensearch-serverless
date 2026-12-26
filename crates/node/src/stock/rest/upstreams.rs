//! Where the member forwards HTTP requests: the Java nodes' HTTP publish
//! addresses, learnt by asking each node of the applied state for its
//! `http` and `plugins` info over transport (`cluster:monitor/nodes/info[n]`)
//! once, when it joins (a restarted node is a new one). A node that does not
//! answer is asked again after 5 s, doubling to 5 min. Nothing is
//! configured: the cluster says where its nodes listen. A Rust node is never
//! an upstream.
//!
//! A node answering with the security plugin installed means every request
//! is forwarded, local reads included, so the plugin authenticates each
//! one, from then on. Until every node has answered without it, the member
//! does not take its absence as known: it never answers a request the
//! plugin could have refused.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use oss_stock_wire::nodes::{NodesInfoRequest, PeerInfo, actions};
use oss_transport::client::{Call, Client, PeerId};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::Input;

use super::super::committed::Committed;

/// The plugin whose presence makes the member forward every request.
pub(crate) const SECURITY_PLUGIN: &str = "opensearch-security";
/// How long one node may take to answer.
const ASK_TIMEOUT: Duration = Duration::from_secs(10);
/// How soon a node that did not answer is asked again; each miss in a row
/// doubles it, up to [`MAX_RETRY`].
const RETRY: Duration = Duration::from_secs(5);
/// The longest wait between asks of a node that does not answer.
const MAX_RETRY: Duration = Duration::from_secs(300);
/// The largest request written.
const MAX_REQUEST: usize = 1 << 10;

/// Nodes asked at once; more wait for the next batch.
const ASK_AT_ONCE: usize = 8;

/// What the nodes said.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Known {
    /// `http://ip:port` of each Java node serving HTTP, in node order.
    pub(crate) bases: Vec<String>,
    /// The smallest `http.max_content_length` among them.
    pub(crate) max_body: u64,
    /// Whether a node has ever said it runs the security plugin. Once set
    /// it stays set: a node that stops answering never counts as one
    /// without the plugin.
    pub(crate) security: bool,
    /// Whether every other node has answered, so `security: false` means
    /// no node runs the plugin rather than that some did not say.
    pub(crate) checked: bool,
    /// Each node's base, by node id.
    pub(crate) by_node: BTreeMap<String, String>,
}

/// The upstreams, unknown until the first answer.
#[derive(Default)]
pub(crate) struct Upstreams {
    known: RwLock<Option<Arc<Known>>>,
    next: AtomicUsize,
    /// Whether the Java nodes serve HTTPS (`plugins.security.ssl.http.enabled`).
    https: bool,
}

impl Upstreams {
    /// Upstreams of Java nodes serving HTTPS: their bases are `https://`.
    pub(crate) fn over_https() -> Self {
        Self {
            https: true,
            ..Self::default()
        }
    }

    /// What is known, if any node answered yet.
    pub(crate) fn known(&self) -> Option<Arc<Known>> {
        self.known
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Replaces what is known.
    pub(crate) fn set(&self, known: Known) {
        *self.known.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(known));
    }

    /// The next upstream in turn, for spreading requests.
    pub(crate) fn turn(&self) -> usize {
        self.next.fetch_add(1, Ordering::Relaxed)
    }
}

/// Asks one node for its `http` and `plugins` info.
pub(crate) trait AskInfo: Send + Sync {
    /// The node's answer; the wait ends early once `give_up` says so.
    ///
    /// # Errors
    ///
    /// The call failing or an answer that does not read, in words.
    fn ask(&self, node: &DiscoveryNode, give_up: &dyn Fn() -> bool) -> Result<PeerInfo, String>;
}

/// Asks over the member's transport client.
pub(crate) struct OverTransport(pub(crate) Arc<Client>);

impl AskInfo for OverTransport {
    fn ask(&self, node: &DiscoveryNode, give_up: &dyn Fn() -> bool) -> Result<PeerInfo, String> {
        let port = u16::try_from(node.address.port).map_err(|e| e.to_string())?;
        let peer = PeerId {
            address: SocketAddr::new(node.address.ip, port),
            // ALLOC: one ephemeral id a node asked.
            ephemeral_id: Some(node.ephemeral_id.clone()),
            zone: None,
        };
        let request = NodesInfoRequest {
            header: Default::default(),
            // ALLOC: two metric names a node asked.
            metrics: vec!["http".to_owned(), "plugins".to_owned()],
        };
        let mut body = Vec::new();
        request
            .write(&mut oss_transport::stream::Output::new(
                &mut body,
                MAX_REQUEST,
            ))
            .map_err(|e| e.to_string())?;
        let call = Call {
            action: actions::INFO,
            headers: &[],
            compress: false,
            deadline: super::deadline(ASK_TIMEOUT),
        };
        // The answer is bounded by the client's frame limit.
        let answer = self
            .0
            .call_until(&peer, call, give_up, |out| out.bytes(&body))
            .map_err(|e| format!("{e:?}"))?;
        PeerInfo::read(&mut Input::new(answer.message())).map_err(|e| e.to_string())
    }
}

/// What one node said that matters here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Said {
    /// The node's id.
    node: String,
    /// `http://ip:port` (or `https://`), for a Java node serving HTTP.
    base: Option<String>,
    /// Its `http.max_content_length`, when it serves HTTP.
    max_body: Option<u64>,
    /// Whether it runs the security plugin.
    security: bool,
}

impl Said {
    /// What `info` says, its base `https://` when `https`. A Rust node is
    /// never an upstream: one forwarding to another could loop, and neither
    /// runs the security plugin.
    pub(crate) fn of(info: &PeerInfo, https: bool) -> Self {
        let scheme = if https { "https" } else { "http" };
        let rust = info
            .build
            .hash
            .starts_with(crate::read_forward::BUILD_PREFIX);
        let http = info.http.as_ref().filter(|_| !rust);
        Self {
            node: info.node.id.clone(),
            base: http.map(|http| {
                let ip = http.publish.ip;
                if ip.is_ipv6() {
                    format!("{scheme}://[{ip}]:{}", http.publish.port)
                } else {
                    format!("{scheme}://{ip}:{}", http.publish.port)
                }
            }),
            max_body: http
                .and_then(|http| u64::try_from(http.max_content_length).ok())
                .filter(|&n| n > 0),
            security: info
                .plugins
                .as_ref()
                .is_some_and(|p| p.has_plugin(SECURITY_PLUGIN)),
        }
    }
}

/// What the nodes said, `None` for one that has not answered; `security`
/// is whether a node ever said it runs the plugin.
pub(crate) fn known<'a>(said: impl Iterator<Item = Option<&'a Said>>, security: bool) -> Known {
    let mut known = Known {
        security,
        checked: true,
        ..Known::default()
    };
    let mut max_body: Option<u64> = None;
    for said in said {
        let Some(said) = said else {
            known.checked = false;
            continue;
        };
        if let Some(base) = &said.base {
            // ALLOC: one base a Java node serving HTTP, twice.
            known.bases.push(base.clone());
            known.by_node.insert(said.node.clone(), base.clone());
        }
        if let Some(n) = said.max_body {
            max_body = Some(max_body.map_or(n, |m| m.min(n)));
        }
        known.security |= said.security;
    }
    known.max_body = max_body.unwrap_or(0);
    known
}

/// The thread that keeps [`Upstreams`] current; it ends when the slot
/// closes.
pub(crate) fn watch(
    committed: Arc<Committed>,
    me: String,
    ask: Arc<dyn AskInfo>,
    upstreams: Arc<Upstreams>,
) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("stock-http-up".to_owned())
        .spawn(move || run(&committed, &me, ask.as_ref(), &upstreams))
}

/// A node of the applied state, by id and ephemeral id: a restarted node
/// is a new one, asked again.
type Key = (String, String);

fn run(committed: &Committed, me: &str, ask: &dyn AskInfo, upstreams: &Upstreams) {
    let mut seq = u64::MAX;
    // Every other node of the last state, and what it said, if it has.
    let mut nodes: BTreeMap<Key, (DiscoveryNode, Option<Said>)> = BTreeMap::new();
    let mut security = false;
    let mut retry_at: Option<Instant> = None;
    let mut backoff = RETRY;
    let give_up = || committed.is_closed();
    loop {
        let deadline = retry_at.unwrap_or_else(|| super::deadline(Duration::MAX));
        let seen = committed.wait_change(seq, deadline);
        if seen.closed {
            return;
        }
        seq = seen.changes;
        let Some(state) = seen.state else { continue };
        let before = nodes.len();
        let mut added = false;
        // ALLOC: one key a node, once a change of state.
        let keys: BTreeSet<Key> = state
            .nodes
            .nodes
            .iter()
            .filter(|(id, _)| id != me)
            .map(|(_, n)| (n.id.clone(), n.ephemeral_id.clone()))
            .collect();
        nodes.retain(|key, _| keys.contains(key));
        let removed = nodes.len() != before;
        for (_, node) in state.nodes.nodes.iter().filter(|(id, _)| id != me) {
            let key = (node.id.clone(), node.ephemeral_id.clone());
            if let std::collections::btree_map::Entry::Vacant(slot) = nodes.entry(key) {
                // ALLOC: one entry a node that joined.
                slot.insert((node.clone(), None));
                added = true;
            }
        }
        let due = retry_at.is_some_and(|at| Instant::now() >= at);
        let first = upstreams.known().is_none();
        if !added && !removed && !due && !first {
            continue;
        }
        if added {
            // A node that joined has not said whether it runs the security
            // plugin: what is known reads unchecked until it has.
            upstreams.set(known(
                nodes.values().map(|(_, said)| said.as_ref()),
                security,
            ));
        }
        if due || added {
            // ALLOC: one reference a node not yet answered, once a change.
            let mut asking: Vec<&mut (DiscoveryNode, Option<Said>)> = nodes
                .values_mut()
                .filter(|(_, said)| said.is_none())
                .collect();
            for batch in asking.chunks_mut(ASK_AT_ONCE) {
                ask_batch(ask, batch, &give_up, upstreams.https);
                if committed.is_closed() {
                    return;
                }
            }
        }
        let known = known(nodes.values().map(|(_, said)| said.as_ref()), security);
        security = known.security;
        let unanswered = nodes.values().filter(|(_, said)| said.is_none()).count();
        oss_obs::info!(
            "stock http upstreams",
            upstreams = known.bases.len(),
            security = known.security,
            unanswered = unanswered
        );
        upstreams.set(known);
        if unanswered == 0 {
            retry_at = None;
            backoff = RETRY;
        } else {
            retry_at = Some(super::deadline(backoff));
            backoff = backoff.saturating_mul(2).min(MAX_RETRY);
        }
    }
}

/// Asks each node of `batch` at once, one scoped thread a node; a node
/// whose thread cannot start stays unanswered, for the next retry.
fn ask_batch(
    ask: &dyn AskInfo,
    batch: &mut [&mut (DiscoveryNode, Option<Said>)],
    give_up: &(dyn Fn() -> bool + Sync),
    https: bool,
) {
    std::thread::scope(|scope| {
        for entry in batch.iter_mut() {
            let (node, said) = &mut **entry;
            let name = node.name.clone();
            let spawned = std::thread::Builder::new()
                .name("stock-http-ask".to_owned())
                .spawn_scoped(scope, move || match ask.ask(node, give_up) {
                    Ok(info) => *said = Some(Said::of(&info, https)),
                    Err(why) => oss_obs::warn!(
                        "stock node did not say where it serves http",
                        node = node.name.as_str(),
                        why = why.as_str()
                    ),
                });
            if let Err(why) = spawned {
                oss_obs::warn!(
                    "stock node not asked where it serves http",
                    node = name.as_str(),
                    why = why.to_string().as_str()
                );
            }
        }
    });
}

#[cfg(test)]
#[path = "upstreams_tests.rs"]
mod tests;
