//! The HTTP edge: server, streaming bodies and routing.
//!
//! A blocking HTTP/1.1 server on a fixed pool of worker threads
//! ([ADR 0006](../../../docs/adr/0006-http-stack.md)). Every buffer it uses is
//! charged to the node's request-body pool when it starts, and a request
//! with a body takes a body buffer before a byte of the body is read. Bodies
//! stream to the handler in chunks of one buffer, and responses stream back
//! the same way (ADR 0004). [`json::Tokenizer`] and [`ndjson::Splitter`]
//! parse those chunks without holding a whole body. Errors are OpenSearch's
//! error bodies. Search semantics live in the role crates; this crate knows
//! HTTP.

mod admission;
mod authorizer;
mod body;
mod body_encoding;
mod checks;
mod config;
mod conn;
pub mod cost;
mod error;
pub mod filter_path;
mod guard;
mod head;
mod inbound;
pub mod json;
mod json_out;
mod linger;
mod local;
mod method;
mod namespace;
pub mod ndjson;
mod params;
mod parked;
pub mod peer;
mod preface;
mod proxy_claims;
mod query;
mod request;
mod response;
mod response_parts;
mod router;
mod server;
mod shared;
mod tenant;
mod timed;
mod token_param;
mod trace_edge;
mod trusted;

pub use admission::{Decision, Permit, QueueEvent, SearchAdmission};
pub use authorizer::{Authorization, Authorizer, RequestGate, RequestPermit};
pub use body::Body;
pub use config::{ConfigError, ServerConfig};
pub use error::{Exception, Meta, RestError};
pub use guard::{Admission, Denial, Guard, Identity, Permissions, Verdict};
pub use head::Version;
pub use json_out::write_str as write_json_str;
pub use local::{Local, Reply};
pub use method::{Method, MethodSet};
pub use namespace::{
    Asked, BodyTap, Continued, Held as SharedIndexMap, IndexMap, ItemPlace,
    Placer as SharedItemPlace, RequestHook, RequestObserver, ResponseHook,
};
pub use params::unrecognized_names;
pub use parked::QueueStats;
pub use preface::Transport;
pub use proxy_claims::{Claim, PROXY_SECRET_HEADER, ProxyClaims, ProxyHeaders};
pub use query::decode_component;
pub use request::Request;
pub use response::{BodyWriter, JSON, Length, Response};
pub use router::{
    Divert, Diverting, FALLBACK_PATTERN, GatedRoute, Handler, MAX_SEGMENTS, RouteError,
    RouteRegistration, Router,
};
pub use server::{Counters, Server, StartError};
pub use tenant::{MAX_TENANT_BYTES, RequestedTenant};
pub use trusted::{ADDR_HEADER, SECRET_HEADER, SUBJECT_HEADER, TrustedSecret};
