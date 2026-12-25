//! [`Peer`] over the signed transport client.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_transport::actions::state::{MAX_BODY_BYTES, StateFrame};
use oss_transport::auth::{Authenticator, MAC_HEADER, identity};
use oss_transport::client::{Call, CallError, Client, PeerId};
use oss_transport::stream::Output;

use super::{LeaseOf, LinkError, PLACE_HEADER, Peer, PeerProcess, UNREACHED_HEADER, Unreached};
use crate::state_role::address_book::AddressBook;

/// [`Peer`] over the transport client.
pub struct TransportLink {
    client: Arc<Client>,
    auth: Arc<Authenticator>,
    lease_of: Box<LeaseOf>,
    book: Option<Arc<AddressBook>>,
}

impl TransportLink {
    /// Calls through `client`, signed with `auth`, to the process
    /// `lease_of` names.
    #[must_use]
    pub fn new(client: Arc<Client>, auth: Arc<Authenticator>, lease_of: Box<LeaseOf>) -> Self {
        Self {
            client,
            auth,
            lease_of,
            book: None,
        }
    }

    /// The same, finding a node no live lease names at the address `book`
    /// lists for it, once the handshake there names that node.
    #[must_use]
    pub fn with_addresses(mut self, book: Arc<AddressBook>) -> Self {
        self.book = (!book.is_empty()).then_some(book);
        self
    }

    /// The listed voters' address book, when any voter is listed.
    #[must_use]
    pub fn addresses(&self) -> Option<&Arc<AddressBook>> {
        self.book.as_ref()
    }

    /// The process `node` is now, and whether its address told: what the
    /// address answered as lately (a lease may name a process gone), else
    /// its live lease, else what the address answers as now.
    fn process(&self, node: &str, timeout: Duration) -> Option<(PeerProcess, bool)> {
        let book = self.book.as_ref();
        if let Some(found) = book.and_then(|b| b.remembered(node)) {
            return Some((found, true));
        }
        if let Some(leased) = (self.lease_of)(node) {
            return Some((leased, false));
        }
        book?.confirm(node, timeout).map(|found| (found, true))
    }
}

impl Peer for TransportLink {
    fn present(&self, node: &str) -> bool {
        let book = self.book.as_ref();
        (self.lease_of)(node).is_some() || book.is_some_and(|b| b.remembered(node).is_some())
    }

    fn call(
        &self,
        node: &str,
        action: &'static str,
        frame: &StateFrame,
        timeout: Duration,
    ) -> Result<Vec<u8>, LinkError> {
        self.call_hinted(node, action, frame, timeout, Unreached::default())
    }

    fn call_hinted(
        &self,
        node: &str,
        action: &'static str,
        frame: &StateFrame,
        timeout: Duration,
        unreached: Unreached<'_>,
    ) -> Result<Vec<u8>, LinkError> {
        let started = Instant::now();
        let (lease, listed) = self.process(node, timeout).ok_or(LinkError::Unreachable)?;
        // What a confirmation took comes out of the call's time.
        let timeout = timeout.saturating_sub(started.elapsed());
        let leased = (!listed).then(|| lease.ephemeral_id.clone());
        let answer = self.call_process(lease, (action, unreached), frame, timeout);
        let missed = answer == Err(LinkError::Unreachable);
        let Some(book) = self.book.as_ref().filter(|_| missed) else {
            return answer;
        };
        // Nothing reached the process confirmed there: ask the address again.
        if listed {
            book.forget(node);
            return answer;
        }
        // The lease names a process gone: the address may answer as another.
        let left = timeout.saturating_sub(started.elapsed());
        match book.confirm(node, left) {
            Some(found) if Some(&found.ephemeral_id) != leased.as_ref() => {
                let left = timeout.saturating_sub(started.elapsed());
                self.call_process(found, (action, unreached), frame, left)
            }
            _ => answer,
        }
    }
}

impl TransportLink {
    fn call_process(
        &self,
        lease: PeerProcess,
        (action, unreached): (&'static str, Unreached<'_>),
        frame: &StateFrame,
        timeout: Duration,
    ) -> Result<Vec<u8>, LinkError> {
        // ALLOC: one request message, at most the frame's body cap.
        let mut message = Vec::new();
        frame
            .write(&mut Output::new(
                &mut message,
                MAX_BODY_BYTES.saturating_add(1_024),
            ))
            .map_err(|_| LinkError::Unreachable)?;
        // ALLOC: the members this caller could not reach, at most a
        // group's, signed with the rest.
        let mut headers: Vec<(String, String)> = Vec::new();
        if !unreached.ids.is_empty() {
            let ids: Vec<String> = unreached.ids.iter().map(u64::to_string).collect();
            headers.push((UNREACHED_HEADER.to_owned(), ids.join(",")));
            headers.push((PLACE_HEADER.to_owned(), unreached.place.to_string()));
        }
        let mac = self
            .auth
            .sign(
                action,
                &message,
                &identity(&lease.node_id, &lease.ephemeral_id),
                &headers,
            )
            .ok_or(LinkError::Unreachable)?;
        headers.push((MAC_HEADER.to_owned(), mac));
        let peer = PeerId {
            address: lease.address,
            ephemeral_id: Some(lease.ephemeral_id),
            zone: lease.zone.clone(),
        };
        let call = Call {
            action,
            headers: &headers,
            compress: false,
            deadline: Instant::now()
                .checked_add(timeout)
                .unwrap_or_else(Instant::now),
        };
        // A peer that accepts and never answers costs a quarter of the
        // attempt (at most the connect timeout), the share after which the
        // client passes a member over: the caller has other members to ask,
        // and a quiet group's followers elect only once told.
        let within = timeout.checked_div(4).unwrap_or_default();
        match self
            .client
            .call_opening_quickly(&peer, call, within, |out| out.bytes(&message))
        {
            Ok(answer) => Ok(answer.message().to_vec()),
            Err(CallError::Busy) => Err(LinkError::Busy),
            Err(CallError::Remote(e)) if e.http_status() == 429 => Err(LinkError::Busy),
            Err(CallError::Remote(e)) if e.is_action_not_found() => Err(LinkError::Unreachable),
            // The handler refuses before it proposes anything: a bad
            // request (400) or "starting". Any other remote failure may
            // come after the proposal, so a write is not retried.
            Err(CallError::Remote(e)) if e.http_status() == 400 => Err(LinkError::Unreachable),
            // Connect or handshake timed out, or the host is unreachable: no
            // request byte went out.
            Err(CallError::Refused | CallError::Unreached | CallError::Unauthorized(_)) => {
                Err(LinkError::Unreachable)
            }
            // Another process answers at the lease's address (the node
            // restarted), or the peer speaks a version this node does not:
            // both are found in the handshake, before the request went out.
            Err(CallError::WrongPeer(_) | CallError::OtherVersion(_)) => {
                Err(LinkError::Unreachable)
            }
            Err(_) => Err(LinkError::Lost),
        }
    }
}
