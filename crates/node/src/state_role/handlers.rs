//! The two actions' handlers ([ADR 0904] T2, T3): a replica message is
//! queued and acknowledged at once; a client call waits for the driver on
//! a lane of its own.
//!
//! [ADR 0904]: ../../../../docs/adr/0904-the-state-role-speaks-over-the-transport.md

use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use oss_state::NodeId;
use oss_state::wire::{decode_msg, decode_request, encode_reply};
use oss_transport::actions::state::StateFrame;
use oss_transport::auth::{MAC_HEADER, sender_of};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

use super::service::Service;

/// The group's voters: a numeric id each, and the node id that speaks for
/// it on the transport.
#[derive(Clone, Debug)]
pub struct Members {
    /// The group.
    pub group: u64,
    /// `(voter id, node id)` at boot.
    pub voters: Vec<(NodeId, String)>,
    /// Members the group added since, written by the sender as it learns
    /// them; a replica removed later is still accepted (the group ignores
    /// it, and its farewell must arrive).
    pub learned: super::link::Learned,
}

impl Members {
    /// The voter a verified request's sender is, from the header the
    /// signing put there; `None` for anyone who is not a member.
    pub fn voter_of(&self, request: &Request<'_>) -> Option<NodeId> {
        let header = request.variable.header(MAC_HEADER)?;
        let node = sender_of(header)?.split('/').next()?;
        let found = self.voters.iter().find(|(_, n)| n == node);
        if let Some((id, _)) = found {
            return Some(*id);
        }
        self.learned
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|(_, n)| n == node)
            .map(|(id, _)| *id)
    }
}

/// The service a node runs, or nothing while it starts, restarts after a
/// disk failure, or is off.
#[derive(Default)]
pub struct ServiceSlot {
    service: RwLock<Option<Arc<Service>>>,
    learned: super::link::Learned,
}

impl ServiceSlot {
    /// The members the group added since boot, shared with the sender.
    #[must_use]
    pub fn learned(&self) -> super::link::Learned {
        Arc::clone(&self.learned)
    }

    /// Sets the running service.
    pub fn set(&self, service: Arc<Service>) {
        *self.service.write().unwrap_or_else(PoisonError::into_inner) = Some(service);
    }

    /// Takes the service away.
    pub fn clear(&self) -> Option<Arc<Service>> {
        self.service
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// The running service, if a live one is set.
    pub fn get(&self) -> Option<Arc<Service>> {
        self.service
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .filter(|s| !s.failed() && !s.removed())
    }
}

fn bad(why: &str) -> RemoteException {
    RemoteException::status(why, "BAD_REQUEST")
}

/// Answers `internal:serverless/state/replica`.
pub struct ReplicaHandler {
    members: Members,
    service: Arc<ServiceSlot>,
}

impl ReplicaHandler {
    /// Handles messages for the group's service once it is set.
    pub fn new(members: Members, service: Arc<ServiceSlot>) -> Self {
        Self { members, service }
    }
}

impl Handler for ReplicaHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let frame = StateFrame::read(&mut Input::new(request.message))
            .map_err(|_| bad("malformed state frame"))?;
        if frame.group != self.members.group {
            return Err(bad("not this node's group"));
        }
        let from = self
            .members
            .voter_of(request)
            .ok_or_else(|| RemoteException::security("not a member of the group", "FORBIDDEN"))?;
        let msg = decode_msg(&frame.body).ok_or_else(|| bad("malformed replica message"))?;
        let service = self
            .service
            .get()
            .ok_or_else(|| RemoteException::rejected("the state role is starting"))?;
        // A full queue drops the message, as the network may.
        service.recv(from, msg);
        StateFrame::ack(out).map_err(|_| bad("answer"))
    }
}

/// Answers `internal:serverless/state/call`.
pub struct CallHandler {
    group: u64,
    wait: Duration,
    service: Arc<ServiceSlot>,
}

impl CallHandler {
    /// Runs calls on the group's service once it is set, each waiting at
    /// most `wait` for the driver. `wait` must not exceed the clients'
    /// per-attempt timeout, or a worker stays parked after its caller left.
    pub fn new(group: u64, wait: Duration, service: Arc<ServiceSlot>) -> Self {
        Self {
            group,
            wait,
            service,
        }
    }
}

impl Handler for CallHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let frame = StateFrame::read(&mut Input::new(request.message))
            .map_err(|_| bad("malformed state frame"))?;
        if frame.group != self.group {
            return Err(bad("not this node's group"));
        }
        let call = decode_request(&frame.body).ok_or_else(|| bad("malformed state request"))?;
        let service = self
            .service
            .get()
            .ok_or_else(|| RemoteException::rejected("the state role is starting"))?;
        let reply = service.call(call, self.wait);
        // ALLOC: one reply body, at most a page of keys.
        let mut body = Vec::new();
        encode_reply(&reply, &mut body);
        // After the driver has answered, a failure is not a refusal: it is
        // not a 400, so a client never replays the write.
        StateFrame {
            group: self.group,
            body,
            ..StateFrame::default()
        }
        .write(out)
        .map_err(|_| RemoteException::status("answer too large", "INTERNAL_SERVER_ERROR"))
    }
}
