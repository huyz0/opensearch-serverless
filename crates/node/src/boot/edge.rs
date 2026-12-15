//! Starting the protocol front beside the HTTP/1.1 server (docs/adr/0058).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use oss_mem::MemoryBudget;

use super::{BootError, NodeConfig};
use crate::assemble::Running;

/// The address the front bridges to: the server's own, with an unspecified host read as loopback.
fn upstream_of(bound: SocketAddr) -> SocketAddr {
    match bound.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => {
            SocketAddr::new(Ipv4Addr::LOCALHOST.into(), bound.port())
        }
        IpAddr::V6(ip) if ip.is_unspecified() => {
            SocketAddr::new(Ipv6Addr::LOCALHOST.into(), bound.port())
        }
        _ => bound,
    }
}

/// The running front, if any; stopped before the server it bridges to.
pub(super) struct Front {
    #[cfg(feature = "edge")]
    edge: Option<oss_edge::Edge>,
}

impl super::Node {
    /// The address the gRPC listener bound, when the `edge` feature is built and one is set.
    #[must_use]
    pub fn grpc_addr(&self) -> Option<SocketAddr> {
        #[cfg(feature = "edge")]
        return self.edge.edge.as_ref().and_then(oss_edge::Edge::grpc_addr);
        #[cfg(not(feature = "edge"))]
        None
    }
}

impl super::Node {
    /// The address the TLS listener bound, when the `edge` feature is built and one is set.
    #[must_use]
    pub fn tls_addr(&self) -> Option<SocketAddr> {
        #[cfg(feature = "edge")]
        return self.edge.edge.as_ref().and_then(oss_edge::Edge::tls_addr);
        #[cfg(not(feature = "edge"))]
        None
    }
}

impl super::Node {
    /// The address the clear-text HTTP/2 listener bound, when the `edge` feature is built and one is set.
    #[must_use]
    pub fn h2c_addr(&self) -> Option<SocketAddr> {
        #[cfg(feature = "edge")]
        return self.edge.edge.as_ref().and_then(oss_edge::Edge::h2c_addr);
        #[cfg(not(feature = "edge"))]
        None
    }
}

impl super::Node {
    /// The UDP address the HTTP/3 listener bound, when the `edge` feature is built and one is set.
    #[must_use]
    pub fn h3_addr(&self) -> Option<SocketAddr> {
        #[cfg(feature = "edge")]
        return self.edge.edge.as_ref().and_then(oss_edge::Edge::h3_addr);
        #[cfg(not(feature = "edge"))]
        None
    }
}

impl Front {
    /// Stops the listeners; streams in flight end with them.
    pub(super) fn stop(&mut self) {
        #[cfg(feature = "edge")]
        drop(self.edge.take());
    }
}

/// With the `edge` feature: starts the front when a listener is configured.
#[cfg(feature = "edge")]
pub(super) fn start(
    config: &NodeConfig,
    running: &Running,
    budget: &MemoryBudget,
    secret: Option<&str>,
    certs: &crate::security_certs::Certificates,
    gate: Option<std::sync::Arc<super::gateway::Child>>,
) -> Result<Front, BootError> {
    use std::time::Duration;
    proxy_secret_needs_tls(config)?;
    let s = &config.edge;
    if !s.enabled() {
        return Ok(Front { edge: None });
    }
    let mut edge =
        oss_edge::EdgeConfig::new(upstream_of(running.addr()), config.rest_config().workers);
    edge.output_gate = gate.map(|g| g as std::sync::Arc<dyn oss_edge::OutputGate>);
    edge.h2c = s.h2c;
    edge.tls = s.tls;
    edge.h3 = s.h3;
    edge.h3_connection_overhead = s.h3_connection_overhead;
    edge.grpc = s.grpc;
    edge.grpc_max_message = s
        .grpc_max_message
        .min(usize::try_from(config.rest_config().max_content_length).unwrap_or(usize::MAX));
    edge.cert.clone_from(&s.cert);
    edge.key.clone_from(&s.key);
    edge.client_ca.clone_from(&s.client_ca);
    edge.subject_attribute.clone_from(&s.subject_attribute);
    edge.trusted_secret = secret.map(oss_edge::Secret::new);
    if let Some(n) = s.max_streams {
        edge.max_streams = n;
    }
    edge.max_connections = s.max_connections;
    edge.handshake_timeout = Duration::from_millis(s.handshake_millis);
    edge.idle_timeout = Duration::from_millis(s.idle_millis);
    edge.stream_buffer = s.stream_buffer;
    edge.connection_overhead = s.connection_overhead;
    edge.threads = s.threads;
    let edge = oss_edge::Edge::start(edge, budget)
        .map_err(|e| BootError::Config(format!("edge: {e:?}")))?;
    if let Some(loaded) = edge.certificates() {
        certs.set_http(loaded.iter().map(entry_of).collect());
    }
    if let Some(reloader) = edge.reloader() {
        certs.set_reload(std::sync::Arc::new(EdgeReload(reloader)));
    }
    Ok(Front { edge: Some(edge) })
}

/// The edge's reloader, as the node's view asks it.
#[cfg(feature = "edge")]
struct EdgeReload(std::sync::Arc<oss_edge::reload::Reloader>);

#[cfg(feature = "edge")]
impl crate::security_certs::CertReload for EdgeReload {
    fn reload(
        &self,
        same_names: bool,
    ) -> Result<Option<Vec<crate::security_certs::CertEntry>>, String> {
        Ok(match self.0.reload(same_names)? {
            oss_edge::reload::Outcome::Unchanged => None,
            oss_edge::reload::Outcome::Updated { new, .. } => {
                Some(new.iter().map(entry_of).collect())
            }
        })
    }
}

/// A certificate as the node's view holds it.
#[cfg(feature = "edge")]
fn entry_of(c: &oss_edge::cert_info::CertInfo) -> crate::security_certs::CertEntry {
    crate::security_certs::CertEntry {
        subject_dn: c.subject_dn.clone(),
        issuer_dn: c.issuer_dn.clone(),
        san: c.san.clone(),
        serial_number: c.serial_number.clone(),
        not_before: c.not_before.clone(),
        not_after: c.not_after.clone(),
        has_private_key: c.has_private_key,
    }
}

/// Without it, a listener the operator asked for is refused, not ignored.
#[cfg(not(feature = "edge"))]
pub(super) fn start(
    config: &NodeConfig,
    _running: &Running,
    _budget: &MemoryBudget,
    _secret: Option<&str>,
    _certs: &crate::security_certs::Certificates,
    _gate: Option<std::sync::Arc<super::gateway::Child>>,
) -> Result<Front, BootError> {
    let _ = upstream_of;
    proxy_secret_needs_tls(config)?;
    if config.edge.enabled() {
        return Err(BootError::Config(
            "OSS_EDGE_H2C_ADDR, OSS_EDGE_TLS_ADDR, OSS_EDGE_H3_ADDR or OSS_EDGE_GRPC_ADDR is set, and this build has no `edge` feature"
                .into(),
        ));
    }
    if config.edge.client_ca.is_some() {
        return Err(BootError::Config(
            "OSS_EDGE_TLS_CLIENT_CA is set, and this build has no `edge` feature".into(),
        ));
    }
    Ok(Front {})
}

/// Whether the front and the server share a secret: whenever the front runs and bridges over
/// loopback, so its preface vouches for the client's address (docs/adr/0140), and always with
/// client certificates, whose check refuses a non-loopback upstream.
pub(super) fn wants_secret(config: &NodeConfig) -> bool {
    config.edge.client_ca.is_some()
        || (config.edge.enabled() && upstream_of(config.http).ip().is_loopback())
}

/// Refuses a proxy secret unless every client reaches the node over TLS through the front: the
/// secret is a bearer key, so no clear-text listener may carry it (docs/adr/0140).
pub(super) fn proxy_secret_needs_tls(config: &NodeConfig) -> Result<(), BootError> {
    let has_secret = config
        .security_front
        .proxy
        .as_ref()
        .is_some_and(|p| p.secret.is_some());
    if !has_secret {
        return Ok(());
    }
    let e = &config.edge;
    let clear = e.h2c.is_some() || (e.grpc.is_some() && e.cert.is_none());
    if !e.enabled() || clear {
        return Err(BootError::Config(
            "OSS_SECURITY_PROXY_SECRET needs the edge with TLS on every listener: \
             no OSS_EDGE_H2C_ADDR, and OSS_EDGE_GRPC_ADDR only with a certificate"
                .into(),
        ));
    }
    Ok(())
}

/// A fresh per-process secret for the server and the front to share: 32 random bytes, in hex.
pub(super) fn fresh_secret() -> Result<String, BootError> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| BootError::Config("no random bytes for the edge secret".into()))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unspecified_host_is_reached_over_loopback_and_others_are_kept() {
        let at = |s: &str| -> SocketAddr { s.parse().expect("addr") };
        assert_eq!(upstream_of(at("0.0.0.0:9200")), at("127.0.0.1:9200"));
        assert_eq!(upstream_of(at("[::]:9200")), at("[::1]:9200"));
        assert_eq!(upstream_of(at("10.1.2.3:9200")), at("10.1.2.3:9200"));
        assert_eq!(
            upstream_of(at("[2001:db8::1]:9200")),
            at("[2001:db8::1]:9200")
        );
    }

    // docs/specs/security-parity AC-15
    #[test]
    fn a_proxy_secret_needs_tls_on_every_listener_of_the_edge() {
        let at = |s: &str| -> SocketAddr { s.parse().expect("addr") };
        let base = [
            ("OSS_NODE_ID", "n1"),
            ("OSS_STORE", "fs"),
            ("OSS_FS_ROOT", "/data"),
        ];
        let mut config = NodeConfig::from_lookup(|k| {
            base.iter()
                .find(|(name, _)| *name == k)
                .map(|(_, v)| (*v).to_owned())
        })
        .expect("valid");
        assert!(
            proxy_secret_needs_tls(&config).is_ok(),
            "no secret, no rule"
        );
        config.security_front.proxy = Some(crate::security_setting::ProxySettings {
            subjects: Vec::new(),
            subjects_dn: false,
            secret: Some(crate::security_setting::SecretDigest([7; 32])),
            user_header: "x-proxy-user".into(),
            roles_header: "x-proxy-roles".into(),
            separator: ",".into(),
            attr_prefix: None,
        });
        assert!(proxy_secret_needs_tls(&config).is_err(), "no edge");
        config.edge.tls = Some(at("127.0.0.1:0"));
        config.edge.cert = Some("cert.pem".into());
        assert!(proxy_secret_needs_tls(&config).is_ok());
        config.edge.grpc = Some(at("127.0.0.1:0"));
        assert!(proxy_secret_needs_tls(&config).is_ok(), "gRPC over TLS");
        config.edge.cert = None;
        assert!(proxy_secret_needs_tls(&config).is_err(), "clear-text gRPC");
        config.edge.cert = Some("cert.pem".into());
        config.edge.h2c = Some(at("127.0.0.1:0"));
        assert!(proxy_secret_needs_tls(&config).is_err(), "clear-text h2");
    }

    #[test]
    fn the_secret_is_made_when_the_front_bridges_over_loopback() {
        let at = |s: &str| -> SocketAddr { s.parse().expect("addr") };
        let base = [
            ("OSS_NODE_ID", "n1"),
            ("OSS_STORE", "fs"),
            ("OSS_FS_ROOT", "/data"),
        ];
        let mut config = NodeConfig::from_lookup(|k| {
            base.iter()
                .find(|(name, _)| *name == k)
                .map(|(_, v)| (*v).to_owned())
        })
        .expect("valid");
        assert!(!wants_secret(&config), "no front, no secret");
        config.edge.h2c = Some(at("127.0.0.1:0"));
        config.http = at("0.0.0.0:9200");
        assert!(wants_secret(&config));
        config.http = at("10.1.2.3:9200");
        assert!(!wants_secret(&config), "not over loopback");
        config.edge.client_ca = Some("ca.pem".into());
        assert!(wants_secret(&config), "client certificates always share it");
    }
}
