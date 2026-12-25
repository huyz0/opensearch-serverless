//! The member's HTTP listener, on `serverless.node.http_addr` (or stock's
//! `http.host`, `http.port` and `network.host`, which set it): unset, the
//! member serves no HTTP. Until requests are forwarded under the cluster's
//! security plugin, it binds only a loopback address and serves no HTTP
//! on any other.

use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_rest::{Request, Response, RestError, Server, ServerConfig};

use super::super::committed::Committed;
use super::{Forward, Front, Waiters, router};
use crate::boot::persisted::node_settings::NodeSettings;

/// The bytes of request bodies held at once: the routes served read none,
/// so this bounds what a client can make the member hold.
const BODY_BYTES: usize = 16 << 20;

/// HTTP worker threads.
const WORKERS: usize = 16;
/// Local reads that may wait at once: half the workers, so waits never
/// take every one.
const WAITERS: usize = WORKERS / 2;

/// A running listener; dropping it stops it.
pub(crate) struct Listening {
    server: Server,
}

impl Listening {
    /// The address it listens on.
    pub(crate) fn address(&self) -> SocketAddr {
        self.server.local_addr()
    }
}

/// Answers every request the member does not serve itself with a named
/// 503, until forwarding to a Java node is wired.
struct NotForwarded;

impl Forward for NotForwarded {
    fn forward(&self, _: &mut Request<'_>, _: &mut Response<'_>) -> Result<(), RestError> {
        Err(RestError::exception(
            503,
            oss_rest::Exception::new(
                "stock_forward_unavailable_exception",
                "this node answers only local reads (local=true on _cluster/health and _cluster/state); send other requests to a node of the stock cluster",
            ),
        ))
    }
}

/// Starts the listener when `serverless.node.http_addr` is set.
///
/// # Errors
///
/// An address that does not parse, the bind, or the memory split.
pub(crate) fn serve(
    settings: &NodeSettings,
    committed: Arc<Committed>,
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
    // The local reads answer without the cluster's security plugin, so
    // until requests are forwarded with it the member serves loopback only.
    if !address.ip().is_loopback() {
        oss_obs::warn!(
            "stock member serves no http off loopback yet",
            address = address.to_string().as_str()
        );
        return Ok(None);
    }
    let front = Arc::new(Front {
        committed,
        forward: Arc::new(NotForwarded),
        waiters: Waiters::new(WAITERS),
    });
    let budget = BudgetConfig::new(BODY_BYTES)
        .with_pool(Pool::RequestBodies, BODY_BYTES)
        .map_err(|e| format!("memory: {e}"))?;
    let config = ServerConfig {
        workers: WORKERS,
        max_connections: 256,
        body_buffers: 16,
        ..ServerConfig::default()
    };
    let listener = TcpListener::bind(address).map_err(|e| format!("http bind {address}: {e}"))?;
    let routes = router(&front).map_err(|e| format!("http routes: {e:?}"))?;
    let server = Server::start(listener, config, routes, &MemoryBudget::new(&budget))
        .map_err(|e| format!("http server: {e:?}"))?;
    Ok(Some(Listening { server }))
}

#[cfg(test)]
mod tests {
    use crate::boot::persisted::node_settings::{Inputs, NodeSettings};

    use std::sync::Arc;

    use super::super::super::committed::Committed;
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

    #[test]
    fn no_http_address_means_no_listener() {
        assert!(
            serve(&settings(&[]), Arc::new(Committed::default()))
                .expect("serve")
                .is_none()
        );
        let refused = serve(
            &settings(&["serverless.node.http_addr=nope"]),
            Arc::new(Committed::default()),
        );
        assert!(
            refused
                .err()
                .is_some_and(|e| e.contains("http address [nope]"))
        );
        let off_loopback = serve(
            &settings(&["serverless.node.http_addr=0.0.0.0:0"]),
            Arc::new(Committed::default()),
        );
        assert!(off_loopback.expect("serve").is_none());
    }

    #[test]
    fn a_listener_refuses_what_it_does_not_forward_by_name() {
        let listening = serve(
            &settings(&["serverless.node.http_addr=127.0.0.1:0"]),
            Arc::new(Committed::default()),
        )
        .expect("serve")
        .expect("listening");
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        let mut answer = agent
            .get(format!("http://{}/_cluster/health", listening.address()))
            .call()
            .expect("answer");
        assert_eq!(answer.status().as_u16(), 503);
        let body = answer.body_mut().read_to_string().expect("body");
        assert!(
            body.contains("stock_forward_unavailable_exception"),
            "{body}"
        );
    }
}
