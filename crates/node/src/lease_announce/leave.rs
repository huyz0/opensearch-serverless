//! How a node answers a peer's leave.

use std::sync::Arc;

use oss_transport::actions::lease::{AnnounceRequest, AnnounceResponse, LEAVE_ACTION};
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
        self.0.mark(&leaving.node_id, &leaving.ephemeral_id);
        AnnounceResponse { refreshed: true }
            .write(out)
            .map_err(|_| RemoteException::status("lease leave answer", "INTERNAL_SERVER_ERROR"))
    }
}
