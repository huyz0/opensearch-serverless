//! The keys of a gRPC entry: a Unix `socket`, or a TCP `endpoint` with the
//! paths of its mutual `tls` settings, and an optional `deadline_ms`. A
//! native library may have a `deadline_ms`; no other tier has any of them.

use std::net::SocketAddr;

use serde_json::Value;

use super::policy::{PolicyError, PolicyTier};

/// The longest path a policy may name.
const MAX_PATH: usize = 1024;
/// The longest name a plugin's certificate may be checked against.
const MAX_NAME: usize = 253;
/// The longest deadline a policy may give a gRPC plugin's calls.
const MAX_DEADLINE_MS: u64 = 60_000;

/// Where the node finds the PEM files of a plugin's mutual TLS, and the name
/// the plugin's certificate must carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsPaths {
    /// The CA certificates a plugin's certificate must chain to.
    pub ca: String,
    /// The certificate chain the node presents.
    pub cert: String,
    /// The node's private key.
    pub key: String,
    /// The name the plugin's certificate must carry.
    pub server_name: String,
}

/// The gRPC keys of one entry, all absent for another tier.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GrpcKeys {
    /// The Unix socket the plugin listens on.
    pub socket: Option<String>,
    /// The IP address and port the plugin listens on, reached over TLS.
    pub endpoint: Option<SocketAddr>,
    /// The mutual TLS settings of an `endpoint`.
    pub tls: Option<TlsPaths>,
    /// The deadline of each call in milliseconds, when the policy states one.
    pub deadline_ms: Option<u64>,
}

fn path(
    obj: &serde_json::Map<String, Value>,
    at: &str,
    key: &str,
) -> Result<Option<String>, PolicyError> {
    obj.get(key)
        .map(|v| {
            v.as_str()
                .filter(|p| !p.is_empty() && p.len() <= MAX_PATH)
                .map(str::to_owned)
                .ok_or_else(|| PolicyError::at(&format!("{at}.{key}"), "not a path"))
        })
        .transpose()
}

fn tls(v: &Value, at: &str) -> Result<TlsPaths, PolicyError> {
    let at = format!("{at}.tls");
    let obj = v
        .as_object()
        .ok_or_else(|| PolicyError::at(&at, "not an object"))?;
    super::policy::only_keys(obj, &at, &["ca", "cert", "key", "server_name"])?;
    let need = |key: &str| {
        path(obj, &at, key)?.ok_or_else(|| PolicyError::at(&format!("{at}.{key}"), "missing"))
    };
    let (ca, cert, key) = (need("ca")?, need("cert")?, need("key")?);
    let server_name = obj
        .get("server_name")
        .and_then(Value::as_str)
        .filter(|n| !n.is_empty() && n.len() <= MAX_NAME)
        .ok_or_else(|| PolicyError::at(&format!("{at}.server_name"), "missing or too long"))?
        .to_owned();
    Ok(TlsPaths {
        ca,
        cert,
        key,
        server_name,
    })
}

/// The gRPC keys of the entry `obj` at `at`, of tier `tier`.
pub(super) fn grpc_keys(
    obj: &serde_json::Map<String, Value>,
    at: &str,
    tier: PolicyTier,
) -> Result<GrpcKeys, PolicyError> {
    let socket = path(obj, at, "socket")?;
    let endpoint = obj
        .get("endpoint")
        .map(|v| {
            v.as_str()
                .and_then(|s| s.parse::<SocketAddr>().ok())
                .ok_or_else(|| {
                    PolicyError::at(&format!("{at}.endpoint"), "not an IP address and port")
                })
        })
        .transpose()?;
    let tls = obj.get("tls").map(|v| tls(v, at)).transpose()?;
    let deadline_ms = obj
        .get("deadline_ms")
        .map(|v| {
            v.as_u64()
                .filter(|d| (1..=MAX_DEADLINE_MS).contains(d))
                .ok_or_else(|| {
                    PolicyError::at(&format!("{at}.deadline_ms"), "not 1 to 60000 milliseconds")
                })
        })
        .transpose()?;
    let keys = GrpcKeys {
        socket,
        endpoint,
        tls,
        deadline_ms,
    };
    if tier != PolicyTier::Grpc {
        // A native library's calls have a deadline too, past which the
        // library is marked stuck; nothing else here is a native key.
        let deadline_only = GrpcKeys {
            deadline_ms: keys.deadline_ms,
            ..GrpcKeys::default()
        };
        if keys != deadline_only || (tier != PolicyTier::Native && keys.deadline_ms.is_some()) {
            return Err(PolicyError::at(
                at,
                "only a grpc plugin has a socket, an endpoint or tls, and only a grpc or native one a deadline",
            ));
        }
        return Ok(keys);
    }
    if keys.socket.is_some() && keys.endpoint.is_some() {
        return Err(PolicyError::at(
            at,
            "a grpc plugin has a socket or an endpoint, not both",
        ));
    }
    if keys.endpoint.is_some() != keys.tls.is_some() {
        return Err(PolicyError::at(
            at,
            "an endpoint is reached over tls, and only an endpoint has tls",
        ));
    }
    Ok(keys)
}
