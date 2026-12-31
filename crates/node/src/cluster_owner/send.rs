//! The call a forward makes to a shard's owner, and the transport's.

use oss_transport::actions::leader_poll::{LeaderPollRequest, LeaderPollResponse};
use oss_transport::actions::migrate::{
    CountRequest, CountResponse, IdsRequest, IdsResponse, NudgeRequest, NudgeResponse,
};
use oss_transport::actions::placement::{
    HandedRequest, HandedResponse, PrepareRequest, PrepareResponse,
};
use oss_transport::actions::slot_seal::{SealRequest, SealResponse};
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

    /// Asks node `node_id` for the live documents of a shard it holds,
    /// waiting at most `wait`. A sender with no transport asks no one.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the node gone, or the call failed.
    fn count(
        &self,
        _node_id: &str,
        _request: &CountRequest,
        _wait: std::time::Duration,
    ) -> Result<CountResponse, ForwardError> {
        Err(ForwardError::NoPeer)
    }

    /// Asks node `node_id` for a page of a shard it holds, waiting at most
    /// `wait`. A sender with no transport asks no one.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the node gone, or the call failed.
    fn ids(
        &self,
        _node_id: &str,
        _request: &IdsRequest,
        _wait: std::time::Duration,
    ) -> Result<IdsResponse, ForwardError> {
        Err(ForwardError::NoPeer)
    }

    /// Tells node `node_id` that a migration's record changed. A sender
    /// with no transport tells no one.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the node gone, or the call failed.
    fn nudge(
        &self,
        _node_id: &str,
        _action: &'static str,
        _request: &NudgeRequest,
    ) -> Result<NudgeResponse, ForwardError> {
        Err(ForwardError::NoPeer)
    }

    /// Asks node `node_id`, a leader bucket's poller, for the members that
    /// moved. A sender with no transport asks no one.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the node gone, or the call failed.
    fn leader_poll(
        &self,
        _node_id: &str,
        _request: &LeaderPollRequest,
    ) -> Result<LeaderPollResponse, ForwardError> {
        Err(ForwardError::NoPeer)
    }

    /// Asks node `node_id` to seal a shard it holds, or lift its seal,
    /// waiting at most `wait`. A sender with no transport asks no one.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the node gone, or the call failed.
    fn seal(
        &self,
        _node_id: &str,
        _request: &SealRequest,
        _wait: std::time::Duration,
    ) -> Result<SealResponse, ForwardError> {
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

    fn count(
        &self,
        node_id: &str,
        request: &CountRequest,
        wait: std::time::Duration,
    ) -> Result<CountResponse, ForwardError> {
        BulkForwarder::count(self, node_id, request, wait)
    }

    fn ids(
        &self,
        node_id: &str,
        request: &IdsRequest,
        wait: std::time::Duration,
    ) -> Result<IdsResponse, ForwardError> {
        BulkForwarder::ids(self, node_id, request, wait)
    }

    fn nudge(
        &self,
        node_id: &str,
        action: &'static str,
        request: &NudgeRequest,
    ) -> Result<NudgeResponse, ForwardError> {
        BulkForwarder::nudge(self, node_id, action, request)
    }

    fn leader_poll(
        &self,
        node_id: &str,
        request: &LeaderPollRequest,
    ) -> Result<LeaderPollResponse, ForwardError> {
        BulkForwarder::leader_poll(self, node_id, request)
    }

    fn seal(
        &self,
        node_id: &str,
        request: &SealRequest,
        wait: std::time::Duration,
    ) -> Result<SealResponse, ForwardError> {
        BulkForwarder::seal(self, node_id, request, wait)
    }
}
