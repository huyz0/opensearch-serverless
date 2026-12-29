//! The HTTP agent a relay sends with: no redirects, no pooled connections,
//! no headers of its own, no proxy from the environment, bounded waits.

use std::time::Duration;

/// An HTTP agent for relaying: no redirects, no pooled connections, no
/// headers of its own, no proxy from the environment (`HTTP_PROXY` would
/// otherwise see every relayed request, credentials included), `connect`
/// on the connect, and `timeout` on the answer's head and each read after.
pub(crate) fn agent(connect: Duration, timeout: Duration) -> ureq::Agent {
    config(connect, timeout).into()
}

/// [`agent`]'s, its TLS connections made as `tls` says: the roots it
/// trusts and the client certificate it presents.
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
pub(crate) fn agent_with(
    connect: Duration,
    timeout: Duration,
    tls: ureq::tls::TlsConfig,
) -> ureq::Agent {
    builder(connect, timeout).tls_config(tls).build().into()
}

/// [`agent`]'s, its connections made by plain TCP and then `tls`, which
/// takes over every `https` request.
#[allow(
    dead_code,
    reason = "its one caller, the stock member's REST forward, is built only with that mode"
)]
pub(crate) fn agent_over<C>(connect: Duration, timeout: Duration, tls: C) -> ureq::Agent
where
    C: ureq::unversioned::transport::Connector<
            <ureq::unversioned::transport::TcpConnector as ureq::unversioned::transport::Connector>::Out,
        >,
{
    use ureq::unversioned::transport::{Connector, TcpConnector};
    ureq::Agent::with_parts(
        config(connect, timeout),
        TcpConnector::default().chain(tls),
        ureq::unversioned::resolver::DefaultResolver::default(),
    )
}

fn config(connect: Duration, timeout: Duration) -> ureq::config::Config {
    builder(connect, timeout).build()
}

fn builder(
    connect: Duration,
    timeout: Duration,
) -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .max_idle_connections(0)
        .user_agent(ureq::config::AutoHeaderValue::None)
        .accept(ureq::config::AutoHeaderValue::None)
        .accept_encoding(ureq::config::AutoHeaderValue::None)
        .proxy(None)
        .timeout_connect(Some(connect))
        .timeout_recv_response(Some(timeout))
        .timeout_per_read(Some(timeout))
}
