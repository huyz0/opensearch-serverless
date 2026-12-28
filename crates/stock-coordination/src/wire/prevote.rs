//! `PreVoteRequest` and `PreVoteResponse`
//! (`internal:cluster/request_pre_vote`) at wire 3.10.0.

use std::net::IpAddr;

use oss_transport::WireError;
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::stream::{Input, Output, TaskId};

/// A candidate asks whether a peer would vote for it, before it moves
/// any term.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreVoteRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The candidate.
    pub source: DiscoveryNode,
    /// The candidate's current term.
    pub current_term: i64,
}

impl PreVoteRequest {
    /// `PreVoteRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.parent.write(out)?;
        self.source.write(out, false)?;
        out.long(self.current_term)
    }

    /// `new PreVoteRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        Ok(Self {
            parent: TaskId::read(input)?,
            source: DiscoveryNode::read(input)?,
            current_term: input.long("a pre-vote request")?,
        })
    }
}

/// A peer's answer: its current term and last accepted term and version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PreVoteResponse {
    /// The peer's current term.
    pub current_term: i64,
    /// Its last accepted state's term.
    pub last_accepted_term: i64,
    /// Its last accepted state's version (the metadata version at the Zen1
    /// term).
    pub last_accepted_version: i64,
}

impl PreVoteResponse {
    /// `PreVoteResponse.writeTo`.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.long(self.current_term)?;
        out.long(self.last_accepted_term)?;
        out.long(self.last_accepted_version)
    }

    /// `new PreVoteResponse(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a pre-vote response";
        Ok(Self {
            current_term: input.long(WHAT)?,
            last_accepted_term: input.long(WHAT)?,
            last_accepted_version: input.long(WHAT)?,
        })
    }
}

/// `DiscoveryNode.toString`. Attributes print in the node's order, those
/// under a remote-store prefix left out as the Java does; the Java prints
/// its hash map's order, the same for one attribute.
pub fn node_text(node: &DiscoveryNode) -> String {
    let mut text = String::new();
    if !node.name.is_empty() {
        text.push_str(&format!("{{{}}}", node.name));
    }
    text.push_str(&format!(
        "{{{}}}{{{}}}{{{}}}{{{}}}",
        node.id,
        node.ephemeral_id,
        node.host_name,
        address_text(&node.address)
    ));
    if let Some(stream) = &node.stream_address {
        text.push_str(&format!("{{{}}}", address_text(stream)));
    }
    if !node.roles.is_empty() {
        // ALLOC: one string per role of one node.
        let mut roles: Vec<&str> = node.roles.iter().map(|r| r.abbreviation.as_str()).collect();
        roles.sort_unstable();
        text.push_str(&format!("{{{}}}", roles.concat()));
    }
    if !node.attributes.is_empty() {
        // ALLOC: one string per attribute of one node, for a message.
        let pairs: Vec<String> = node
            .attributes
            .iter()
            .filter(|(k, _)| !REMOTE_STORE_PREFIXES.iter().any(|p| k.starts_with(p)))
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        text.push_str(&format!("{{{}}}", pairs.join(", ")));
    }
    text
}

/// `RemoteStoreNodeAttribute.REMOTE_STORE_NODE_ATTRIBUTE_KEY_PREFIX`.
const REMOTE_STORE_PREFIXES: [&str; 2] = ["remote_store", "remote_publication"];

/// `TransportAddress.toString`: `NetworkAddress.format` of the IP and port.
fn address_text(address: &TransportAddress) -> String {
    match address.ip {
        IpAddr::V4(ip) => format!("{ip}:{}", address.port),
        IpAddr::V6(ip) => format!("[{ip}]:{}", address.port),
    }
}
