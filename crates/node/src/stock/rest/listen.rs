//! The member's HTTP listener, on `serverless.node.http_addr` (or stock's
//! `http.host`, `http.port` and `network.host`, which set it): unset, the
//! member serves no HTTP. Off loopback, it answers local reads natively
//! only once every Java node has said it runs no security plugin, and
//! forwards everything else.

use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_rest::{Server, ServerConfig};

use super::super::catalog::settings::RecordStore;
use super::super::committed::Committed;
use super::forward::Relay;
use super::upstreams::{self, AskInfo, Upstreams};
use super::{Front, Waiters, router};
use crate::boot::persisted::node_settings::NodeSettings;

/// The bytes of request bodies held at once: the local reads read none,
/// and a forwarded body streams through these buffers a chunk at a time,
/// so this bounds what a client can make the member hold over plain HTTP;
/// an HTTPS front holds its own beside it.
const BODY_BYTES: usize = 16 << 20;

/// HTTP worker threads. A forwarded request holds one for its whole Java
/// round trip, and a `_bulk` into hybrid shards waits a log window there,
/// so the workers are sized for many clients' bulks at once, not for CPU.
/// Their head, read and write buffers and one body buffer each (about 7.5
/// MiB at 64) stay within [`BODY_BYTES`].
const WORKERS: usize = 64;
/// Local reads that may wait at once.
const WAITERS: usize = 4;
/// Creates read and checked here at once (each then forwarded too).
const CREATES: usize = 1;
/// Requests forwarded at once. With [`WAITERS`] and [`CREATES`] it leaves
/// two workers that neither kind holds.
const FORWARDS: usize = WORKERS - WAITERS - CREATES - 2;
/// Connections the HTTP server holds open; one past them gets its 503.
const CONNECTIONS: usize = 256;
/// HTTP/2 streams in flight through the HTTPS front: every worker but two.
const HTTPS_STREAMS: usize = WORKERS - 2;
/// Connections the HTTPS front holds: the server's bound and some more, so
/// a client past that bound gets the server's 503 over TLS rather than a
/// close before the handshake.
const HTTPS_CONNECTIONS: usize = CONNECTIONS + 32;
/// Requests reading a body at once: one a worker.
const BODY_BUFFERS: usize = WORKERS;

/// A running listener; dropping it stops it. The thread learning the
/// upstreams ends when the applied-state slot closes.
pub(crate) struct Listening {
    /// The HTTPS front, first so it stops before the server it passes to.
    edge: Option<oss_edge::Edge>,
    server: Server,
    max_content_length: u64,
    _upstreams: std::thread::JoinHandle<()>,
}

impl Listening {
    /// The address it listens on.
    pub(crate) fn address(&self) -> SocketAddr {
        self.edge
            .as_ref()
            .and_then(oss_edge::Edge::tls_addr)
            .unwrap_or_else(|| self.server.local_addr())
    }

    /// The address its HTTP server listens on: behind an HTTPS front, a
    /// loopback one.
    #[cfg(test)]
    pub(crate) fn inner_address(&self) -> SocketAddr {
        self.server.local_addr()
    }

    /// The largest body it takes, `http.max_content_length`.
    pub(crate) fn max_content_length(&self) -> u64 {
        self.max_content_length
    }
}

/// Checks what the listener cannot serve, so the member refuses to start
/// before it joins rather than run without HTTP: the HTTPS settings, the
/// certificate and key it would serve, and an address off loopback while
/// the Java nodes serve HTTPS and the member has no certificate. An address
/// that does not parse, or a bind that fails, is left to [`serve`]: the
/// member then follows its cluster without HTTP.
///
/// # Errors
///
/// What the member cannot serve, named.
pub(crate) fn check(settings: &NodeSettings) -> Result<(), String> {
    let Some(text) = settings
        .get("OSS_HTTP_ADDR")
        .filter(|v| !v.trim().is_empty())
    else {
        return Ok(());
    };
    let Ok(address) = text.trim().parse::<SocketAddr>() else {
        return Ok(());
    };
    let tls = super::super::http_tls::read(settings)?;
    https_on_loopback(tls.as_ref(), address, &text)?;
    if let Some((cert, key)) = tls.as_ref().and_then(|t| t.server.as_ref()) {
        oss_edge::check_certificate(cert, key)
            .map_err(|why| format!("the member's https certificate: {why}"))?;
    }
    Ok(())
}

/// Refuses an address off loopback while the Java nodes serve HTTPS and the
/// member has no certificate of its own to serve it.
fn https_on_loopback(
    tls: Option<&super::super::http_tls::Https>,
    address: SocketAddr,
    text: &str,
) -> Result<(), String> {
    if tls.is_some_and(|t| t.server.is_none()) && !address.ip().is_loopback() {
        return Err(format!(
            "http address [{text}] is off loopback and the Java nodes serve HTTPS: give the \
             member [plugins.security.ssl.http.pemcert_filepath] and [pemkey_filepath] to serve \
             HTTPS too, or bind loopback with a TLS proxy in front"
        ));
    }
    Ok(())
}

/// Starts the listener when `serverless.node.http_addr` is set.
///
/// # Errors
///
/// An address that does not parse, the bind, or the memory split.
pub(crate) fn serve(
    settings: &NodeSettings,
    committed: Arc<Committed>,
    me: &str,
    ask: Arc<dyn AskInfo>,
    records: Option<Arc<dyn RecordStore>>,
) -> Result<Option<Listening>, String> {
    let Some(text) = settings
        .get("OSS_HTTP_ADDR")
        .filter(|v| !v.trim().is_empty())
    else {
        return Ok(None);
    };
    let address: SocketAddr = text
        .trim()
        .parse()
        .map_err(|e| format!("http address [{text}]: {e}"))?;
    let tls = super::super::http_tls::read(settings)?;
    https_on_loopback(tls.as_ref(), address, &text)?;
    let serve_tls = tls.as_ref().and_then(|t| t.server.clone());
    let (upstreams, relay) = match tls {
        Some(tls) => {
            let upstreams = Arc::new(Upstreams::over_https());
            let relay = Relay::over_tls(Arc::clone(&upstreams), FORWARDS, tls.client);
            (upstreams, relay)
        }
        None => {
            let upstreams = Arc::new(Upstreams::default());
            let relay = Relay::new(Arc::clone(&upstreams), FORWARDS);
            (upstreams, relay)
        }
    };
    let front = Arc::new(Front {
        committed: Arc::clone(&committed),
        forward: Arc::new(relay),
        waiters: Waiters::new(WAITERS),
        upstreams: Arc::clone(&upstreams),
        loopback: address.ip().is_loopback(),
        records,
        creates: Waiters::named(CREATES, "index creates"),
    });
    let budget = BudgetConfig::new(BODY_BYTES)
        .with_pool(Pool::RequestBodies, BODY_BYTES)
        .map_err(|e| format!("memory: {e}"))?;
    let config = ServerConfig {
        workers: WORKERS,
        max_connections: CONNECTIONS,
        body_buffers: BODY_BUFFERS,
        ..ServerConfig::default()
    };
    let max_content_length = config.max_content_length;
    // Serving HTTPS, the HTTP server listens on loopback behind the front.
    let inner = if serve_tls.is_some() {
        SocketAddr::from(([127, 0, 0, 1], 0))
    } else {
        address
    };
    let listener = TcpListener::bind(inner).map_err(|e| format!("http bind {inner}: {e}"))?;
    let routes = router(&front).map_err(|e| format!("http routes: {e:?}"))?;
    let server = Server::start(listener, config, routes, &MemoryBudget::new(&budget))
        .map_err(|e| format!("http server: {e:?}"))?;
    let edge = match serve_tls {
        Some((cert, key)) => Some(https_front(server.local_addr(), address, cert, key)?),
        None => None,
    };
    // ALLOC: the node id, once.
    let watcher = upstreams::watch(committed, me.to_owned(), ask, upstreams)
        .map_err(|e| format!("the upstreams thread: {e}"))?;
    Ok(Some(Listening {
        edge,
        server,
        max_content_length,
        _upstreams: watcher,
    }))
}

/// The HTTPS front on `address` with the member's certificate and key,
/// passing each connection to the HTTP server on `upstream`. It asks no
/// client certificate: the member cannot forward one to the Java nodes.
/// The server serves no one else (`sole_client`): an HTTP/1.1 connection
/// passes through holding no stream, so the server's own bound of
/// [`CONNECTIONS`] limits them as it does plain HTTP, and its 503 reaches a
/// client past it over TLS. An HTTP/2 stream holds one of every worker but
/// two. It holds its own memory, beside [`BODY_BYTES`]: two stream buffers
/// a stream and an overhead a connection, about 44 MiB.
fn https_front(
    upstream: SocketAddr,
    address: SocketAddr,
    cert: std::path::PathBuf,
    key: std::path::PathBuf,
) -> Result<oss_edge::Edge, String> {
    let mut edge = oss_edge::EdgeConfig::new(upstream, WORKERS);
    edge.sole_client = true;
    edge.max_streams = HTTPS_STREAMS;
    edge.max_connections = HTTPS_CONNECTIONS;
    edge.tls = Some(address);
    edge.cert = Some(cert);
    edge.key = Some(key);
    let charge = edge.charge();
    let budget = BudgetConfig::new(charge)
        .with_pool(Pool::RequestBodies, charge)
        .map_err(|e| format!("https memory: {e}"))?;
    oss_edge::Edge::start(edge, &MemoryBudget::new(&budget))
        .map_err(|e| format!("https listener on {address}: {e:?}"))
}

#[cfg(test)]
mod tests {
    use crate::boot::persisted::node_settings::{Inputs, NodeSettings};

    use std::sync::Arc;

    use oss_stock_wire::nodes::PeerInfo;
    use oss_transport::node::DiscoveryNode;

    use super::super::super::committed::Committed;
    use super::super::upstreams::AskInfo;
    use super::serve;

    fn settings(args: &[&str]) -> NodeSettings {
        let args: Vec<String> = args.iter().map(|a| format!("-E{a}")).collect();
        NodeSettings::load(&Inputs {
            args: &args,
            env: Vec::new(),
            file: None,
            is_persisted: &|_| false,
            is_node_local: &|_| false,
        })
        .expect("settings")
    }

    /// Asks that never answer, so the upstreams stay unknown.
    struct Silent;

    impl AskInfo for Silent {
        fn ask(&self, _: &DiscoveryNode, _: &dyn Fn() -> bool) -> Result<PeerInfo, String> {
            Err("silent".to_owned())
        }
    }

    fn start(address: &str) -> Result<Option<super::Listening>, String> {
        let setting = format!("serverless.node.http_addr={address}");
        let args: &[&str] = if address.is_empty() { &[] } else { &[&setting] };
        serve(
            &settings(args),
            Arc::new(Committed::default()),
            "me",
            Arc::new(Silent),
            None,
        )
    }

    fn get(listening: &super::Listening, path: &str) -> (u16, String) {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        let port = listening.address().port();
        let mut answer = agent
            .get(format!("http://127.0.0.1:{port}{path}"))
            .call()
            .expect("answer");
        let status = answer.status().as_u16();
        (status, answer.body_mut().read_to_string().expect("body"))
    }

    #[test]
    fn as_many_bulks_may_be_forwarded_at_once_as_a_java_node_takes_from_clients() {
        // A forwarded `_bulk` holds its worker for the whole Java round
        // trip, a log window or more on hybrid shards: nine at once turned
        // a sixteenth client away with 429.
        const { assert!(super::FORWARDS >= 48) };
        const { assert!(super::BODY_BUFFERS >= super::FORWARDS) };
        // The buffers of that many workers fit the listener's memory.
        assert!(start("127.0.0.1:0").expect("serve").is_some());
    }

    #[test]
    fn no_http_address_means_no_listener() {
        assert!(start("").expect("serve").is_none());
        assert!(
            start("nope")
                .err()
                .is_some_and(|e| e.contains("http address [nope]"))
        );
    }

    #[test]
    fn until_the_java_nodes_answer_only_loopback_serves_local_reads() {
        let loopback = start("127.0.0.1:0").expect("serve").expect("listening");
        let (status, body) = get(&loopback, "/_cluster/health");
        assert_eq!(status, 503);
        assert!(
            body.contains("no Java node has said where it serves HTTP"),
            "{body}"
        );
        let (status, body) = get(&loopback, "/rig-a/_search");
        assert_eq!(status, 503, "{body}");
        // No state applied yet: the local read itself is answered.
        let (status, body) = get(&loopback, "/_cluster/health?local=true");
        assert_eq!(status, 503);
        assert!(body.contains("cluster_block_exception"), "{body}");

        let any = start("0.0.0.0:0").expect("serve").expect("listening");
        let (status, body) = get(&any, "/_cluster/health?local=true");
        assert_eq!(status, 503);
        assert!(body.contains("security plugin"), "{body}");
    }
}
