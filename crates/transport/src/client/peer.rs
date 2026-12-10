//! What a call names: the peer and what it sends.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

/// A peer as a lease names it: where it listens, which process it is and
/// the zone it declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerId {
    /// The transport address.
    pub address: SocketAddr,
    /// The process's ephemeral id; a node answering under another is refused.
    pub ephemeral_id: Option<String>,
    /// The zone the peer's lease declares, for counting the bytes sent
    /// to it ([`super::ExchangeTap`]); `None` when unknown.
    pub zone: Option<Arc<str>>,
}

/// What a call sends.
#[derive(Debug, Clone, Copy)]
pub struct Call<'a> {
    /// The action.
    pub action: &'a str,
    /// Request headers (the MAC goes here).
    pub headers: &'a [(String, String)],
    /// Whether to compress the request (towards a peer in another zone).
    pub compress: bool,
    /// When to give up.
    pub deadline: Instant,
}
