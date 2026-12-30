//! The security plugin's `cluster:admin/opendistro_security/config/update[n]`:
//! after every change to its configuration index, the node that made it asks
//! every node of the cluster to reload, and fails the change when a node
//! does not answer.
//!
//! Ported from the security plugin's
//! `action/configupdate/TransportConfigUpdateAction.NodeConfigUpdateRequest`,
//! `ConfigUpdateRequest` and `ConfigUpdateNodeResponse` at 3.10.0.0 (read
//! from the bundle's jar). The entity names are sent from 3.1.0 on, so a
//! 2.19 node of a cluster being upgraded sends none.

use oss_transport::node::DiscoveryNode;
use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use super::request::NodesHeader;
use crate::Error;
use crate::common::{read_optional_strings, write_optional_strings, write_strings};

const WHAT: &str = "a security config update";

/// `Version.V_3_1_0`, the first to send the entity names.
const ENTITY_NAMES: WireVersion = WireVersion::from_id(3_010_099);

/// `ConfigUpdateAction.NAME` plus `[n]`.
pub const ACTION: &str = "cluster:admin/opendistro_security/config/update[n]";

/// `NodeConfigUpdateRequest`: the configuration types changed, and the
/// entities in them, when the change names them.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ConfigUpdateNodeRequest {
    /// The parent tasks and the nodes asked.
    pub header: NodesHeader,
    /// The configuration types to reload (`internalusers`, `roles`...).
    pub config_types: Vec<String>,
    /// The entities changed within them, when named.
    pub entity_names: Option<Vec<String>>,
}

impl ConfigUpdateNodeRequest {
    /// `new NodeConfigUpdateRequest(StreamInput)` from a sender of
    /// `version`.
    ///
    /// # Errors
    ///
    /// As the stream reads, or bytes left after the request.
    pub fn read(input: &mut Input<'_>, version: WireVersion) -> Result<Self, Error> {
        let header = NodesHeader::read(input)?;
        let config_types = input.string_array(WHAT)?;
        let entity_names = if version >= ENTITY_NAMES {
            read_optional_strings(input, WHAT)?
        } else {
            None
        };
        input.finish(WHAT)?;
        Ok(Self {
            header,
            config_types,
            entity_names,
        })
    }

    /// `NodeConfigUpdateRequest.writeTo` to a receiver of `version`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>, version: WireVersion) -> Result<(), Error> {
        self.header.write(out)?;
        write_strings(out, &self.config_types)?;
        if version >= ENTITY_NAMES {
            write_optional_strings(out, self.entity_names.as_deref())?;
        }
        Ok(())
    }
}

/// `ConfigUpdateNodeResponse`: the node, the types it reloaded, and a
/// message when it could not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigUpdateNodeResponse {
    /// This node.
    pub node: DiscoveryNode,
    /// The configuration types reloaded.
    pub updated: Vec<String>,
    /// Why some were not, if any.
    pub message: Option<String>,
}

impl ConfigUpdateNodeResponse {
    /// `ConfigUpdateNodeResponse.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.node.write(out, true)?;
        write_strings(out, &self.updated)?;
        out.optional_string(self.message.as_deref())?;
        Ok(())
    }

    /// `new ConfigUpdateNodeResponse(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads, or bytes left after the response.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let node = DiscoveryNode::read(input)?;
        let updated = input.string_array(WHAT)?;
        let message = input.optional_string(WHAT)?;
        input.finish(WHAT)?;
        Ok(Self {
            node,
            updated,
            message,
        })
    }
}

#[cfg(test)]
#[path = "config_update_tests.rs"]
mod tests;
