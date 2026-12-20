//! What a client tells of the bytes it exchanges
//! ([spec](../../../../docs/specs/ebs-cost-meter/SPEC.md)): traffic between
//! zones is billed, and the client is the one place every peer call passes.

/// Told of each call's frames as they cross the wire: the request frame
/// once it is written, the answer frame once it is read. A call that fails
/// before writing tells nothing; one that fails after tells its request.
/// Wire bytes: the fixed and variable headers and the message as sent
/// (compressed, when compressed). Not told, so a small undercount: an
/// answer arriving after its call timed out or dropped by the reader, the
/// part of a request written before a write failed, and connection
/// handshakes.
pub trait ExchangeTap: Send + Sync {
    /// `bytes` of a request frame for `action` went to a peer in `zone`
    /// (`None` when the caller did not know it).
    fn sent(&self, zone: Option<&str>, action: &str, bytes: u64);
    /// `bytes` of an answer frame for `action` came back from that peer.
    fn received(&self, zone: Option<&str>, action: &str, bytes: u64);
}

/// A frame's bytes on the wire: its fixed header, variable header and
/// message as sent.
pub(super) fn wire_bytes(header: &crate::frame::FixedHeader) -> u64 {
    let bytes = crate::frame::FIXED_HEADER_BYTES
        .saturating_add(header.variable_header_bytes)
        .saturating_add(header.message_bytes);
    u64::try_from(bytes).unwrap_or(u64::MAX)
}
