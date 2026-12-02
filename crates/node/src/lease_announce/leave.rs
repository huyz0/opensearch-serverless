//! How a node answers a peer's leave.

use std::sync::Arc;

use oss_transport::actions::lease::{AnnounceRequest, AnnounceResponse, LEAVE_ACTION};
use oss_transport::auth::{MAC_HEADER, identity};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

use crate::departed::Departed;

/// Answers a peer's leave: the process is left out of placement.
pub struct LeaveHandler(pub Arc<Departed>);

impl LeaveHandler {
    /// The action it answers.
    pub const ACTION: &'static str = LEAVE_ACTION;
}

impl Handler for LeaveHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let leaving = AnnounceRequest::read(&mut Input::new(request.message))
            .map_err(|_| RemoteException::status("malformed lease leave", "BAD_REQUEST"))?;
        // Only a process can say it is leaving: the verified sender must be
        // the one the message names.
        let sender = request
            .variable
            .header(MAC_HEADER)
            .and_then(oss_transport::auth::sender_of);
        if sender != Some(identity(&leaving.node_id, &leaving.ephemeral_id).as_str()) {
            return Err(RemoteException::security(
                "a leave must come from the process that leaves",
                "FORBIDDEN",
            ));
        }
        self.0.mark(&leaving.node_id, &leaving.ephemeral_id);
        AnnounceResponse { refreshed: true }
            .write(out)
            .map_err(|_| RemoteException::status("lease leave answer", "INTERNAL_SERVER_ERROR"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_transport::actions::lease::AnnounceRequest;
    use oss_transport::frame::VariableHeader;
    use oss_transport::stream::Output;
    use oss_transport::version::WireVersion;

    #[test]
    fn a_leave_leaves_that_process_out_of_placement_and_reads_nothing() {
        let departed = Arc::<crate::departed::Departed>::default();
        let handler = LeaveHandler(Arc::clone(&departed));
        let mut message = Vec::new();
        AnnounceRequest {
            node_id: "b".to_owned(),
            ephemeral_id: "e2".to_owned(),
        }
        .write(&mut Output::new(&mut message, 64))
        .expect("write");
        let signed = |sender: &str| {
            let mut variable = VariableHeader::default();
            variable.request_headers.push((
                oss_transport::auth::MAC_HEADER.to_owned(),
                format!("1:{sender}:1000:nonce:00"),
            ));
            variable
        };
        // A peer cannot say another process is leaving.
        let other = signed("c/e9");
        let forged = Request {
            action: LeaveHandler::ACTION,
            variable: &other,
            message: &message,
            version: WireVersion::SHELL,
        };
        assert!(
            handler
                .handle(&forged, &mut Output::new(&mut Vec::new(), 16))
                .is_err()
        );
        assert!(!departed.is("b", "e2"));
        let variable = signed("b/e2");
        let request = Request {
            action: LeaveHandler::ACTION,
            variable: &variable,
            message: &message,
            version: WireVersion::SHELL,
        };
        let mut sink = Vec::new();
        handler
            .handle(&request, &mut Output::new(&mut sink, 16))
            .expect("answered");
        assert!(departed.is("b", "e2"));
        assert!(!departed.is("b", "e3"), "a restart is another process");
        let mut bad = Vec::new();
        assert!(
            handler
                .handle(
                    &Request {
                        message: &[],
                        ..request
                    },
                    &mut Output::new(&mut bad, 16)
                )
                .is_err()
        );
    }
}
