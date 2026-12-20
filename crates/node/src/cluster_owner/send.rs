//! The call a forward makes to a shard's owner, and the transport's.

use oss_transport::actions::placement::{
    HandedRequest, HandedResponse, PrepareRequest, PrepareResponse,
};
use oss_transport::actions::write::{BulkRequest, BulkResponse};

use crate::forward::{BulkForwarder, ForwardError};
use crate::push_link::Leases;

/// The call a forward makes to an owner.
pub trait BulkSend: Send + Sync {
    /// Sends `request` to node `node_id` and reads its answer.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the owner gone, or the call failed.
    fn bulk(&self, node_id: &str, request: &BulkRequest<'_>) -> Result<BulkResponse, ForwardError>;

    /// Asks node `node_id` to prepare a shard about to be handed to it. A
    /// sender with no transport asks no one.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the node gone, or the call failed.
    fn prepare(
        &self,
        _node_id: &str,
        _request: &PrepareRequest,
    ) -> Result<PrepareResponse, ForwardError> {
        Err(ForwardError::NoPeer)
    }

    /// Tells node `node_id` a shard's head was handed to it. A sender with
    /// no transport tells no one.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the node gone, or the call failed.
    fn handed(
        &self,
        _node_id: &str,
        _request: &HandedRequest,
    ) -> Result<HandedResponse, ForwardError> {
        Err(ForwardError::NoPeer)
    }
}

impl<L: Leases> BulkSend for BulkForwarder<L> {
    fn bulk(&self, node_id: &str, request: &BulkRequest<'_>) -> Result<BulkResponse, ForwardError> {
        BulkForwarder::bulk(self, node_id, request)
    }

    fn prepare(
        &self,
        node_id: &str,
        request: &PrepareRequest,
    ) -> Result<PrepareResponse, ForwardError> {
        BulkForwarder::prepare(self, node_id, request)
    }

    fn handed(
        &self,
        node_id: &str,
        request: &HandedRequest,
    ) -> Result<HandedResponse, ForwardError> {
        BulkForwarder::handed(self, node_id, request)
    }
}
