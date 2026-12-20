//! The confirm call over the transport: signed as every node-to-node
//! request is, to the process the holder's lease names.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use oss_format::NodeLease;
use oss_transport::actions::copy_confirm::{
    BULK_LANE_HEADER, COPY_CONFIRM_ACTION, CopyConfirmRequest, CopyConfirmResponse,
    MALFORMED_CONFIRM,
};
use oss_transport::auth::{Authenticator, MAC_HEADER, identity};
use oss_transport::client::{Call, CallError, Client, PeerId};
use oss_transport::exception::RemoteException;
use oss_transport::stream::{Input, Output};

use super::{ConfirmLink, LinkError};

/// The largest confirm message: 60 KiB of files and the request's fields.
const MAX_CONFIRM_MESSAGE: usize = 64 << 10;

/// Confirm calls over the transport client, signed.
pub struct TransportConfirmLink {
    client: Arc<Client>,
    auth: Arc<Authenticator>,
}

impl TransportConfirmLink {
    /// A link calling through `client`, signing with `auth`.
    #[must_use]
    pub fn new(client: Arc<Client>, auth: Arc<Authenticator>) -> Self {
        Self { client, auth }
    }
}

impl ConfirmLink for TransportConfirmLink {
    fn confirm(
        &self,
        holder: &NodeLease,
        request: &CopyConfirmRequest,
        deadline: Instant,
    ) -> Result<CopyConfirmResponse, LinkError> {
        let address: SocketAddr = holder.address.parse().map_err(|_| LinkError::Lost)?;
        // ALLOC: one confirm message, at most MAX_CONFIRM_MESSAGE.
        let mut message = Vec::new();
        request
            .write(&mut Output::new(&mut message, MAX_CONFIRM_MESSAGE))
            .map_err(|_| LinkError::Lost)?;
        // A bulk ask waits on the holder's bulk lane: the header is signed.
        let (lane, bulk) = BULK_LANE_HEADER;
        // ALLOC: one header a bulk ask.
        let mut signed: Vec<(String, String)> = Vec::with_capacity(2);
        if request.bulk {
            signed.push((lane.to_owned(), bulk.to_owned()));
        }
        let mac = self
            .auth
            .sign(
                COPY_CONFIRM_ACTION,
                &message,
                &identity(&holder.node_id, &holder.ephemeral_id),
                &signed,
            )
            .ok_or(LinkError::Lost)?;
        let mut headers = signed;
        // ALLOC: the MAC header, one entry.
        headers.push((MAC_HEADER.to_owned(), mac));
        let peer = PeerId {
            address,
            // ALLOC: one ephemeral id a call.
            ephemeral_id: Some(holder.ephemeral_id.clone()),
            // ALLOC: the peer's zone, one short name a call.
            zone: holder.zone().map(std::sync::Arc::from),
        };
        let call = Call {
            action: COPY_CONFIRM_ACTION,
            headers: &headers,
            compress: false,
            deadline,
        };
        let answer = self
            .client
            .call(&peer, call, |out| out.bytes(&message))
            .map_err(|e| match e {
                CallError::Remote(failure) if malformed(&failure) => LinkError::Malformed,
                _ => LinkError::Lost,
            })?;
        CopyConfirmResponse::read(&mut Input::new(answer.message())).map_err(|_| LinkError::Lost)
    }
}

/// Whether `failure` is a holder's refusal of a request it could not read.
fn malformed(failure: &RemoteException) -> bool {
    let root = failure.root();
    root.status.as_deref() == Some("BAD_REQUEST")
        && root.message.as_deref() == Some(MALFORMED_CONFIRM)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_holders_refusal_to_read_the_request_counts_as_malformed() {
        let refusal = RemoteException::status(MALFORMED_CONFIRM, "BAD_REQUEST");
        assert!(malformed(&refusal));
        let address = oss_transport::node::TransportAddress {
            ip: std::net::Ipv4Addr::LOCALHOST.into(),
            host: "127.0.0.1".to_owned(),
            port: 9300,
        };
        let wrapped = RemoteException::remote("n1", address, COPY_CONFIRM_ACTION, refusal);
        assert!(malformed(&wrapped), "as a peer wraps it");
        assert!(!malformed(&RemoteException::status(
            MALFORMED_CONFIRM,
            "INTERNAL_SERVER_ERROR"
        )));
        assert!(!malformed(&RemoteException::status(
            "copy confirm answer",
            "BAD_REQUEST"
        )));
    }
}
