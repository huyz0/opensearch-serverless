//! Distinguishes failed refresh work from an owner that could not serve it.

use oss_transport::actions::write::BulkRequest;
use oss_transport::client::CallError;
use oss_writer::bulk::IndexInfo;

use crate::forward::ForwardError;
use crate::push_link::Leases;
use crate::writer::RefreshFailure;

use super::{BulkSend, ClusterRoutes, IndexSource, NOT_OWNER_MARK};

impl<S: IndexSource, L: Leases, B: BulkSend> ClusterRoutes<S, L, B> {
    pub(super) fn ask_refresh(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
    ) -> Result<(), RefreshFailure> {
        // ALLOC: two bounded index identifiers, no document operations.
        let request = BulkRequest {
            index: index.name.clone(),
            shard: i32::try_from(shard).unwrap_or(i32::MAX),
            index_uuid: Some(index.uuid.clone()),
            refresh: true,
            ..BulkRequest::default()
        };
        match self.send.bulk(node, &request) {
            Ok(response) if response.refreshed => Ok(()),
            // ALLOC: one description of the unsuccessful shard refresh.
            Ok(_) => Err(RefreshFailure::Failed(
                "the owner did not refresh the shard".to_owned(),
            )),
            Err(error) => Err(transport_failure(error)),
        }
    }
}

fn transport_failure(error: ForwardError) -> RefreshFailure {
    let unavailable = match &error {
        ForwardError::NoPeer | ForwardError::Gone | ForwardError::Failed(CallError::Refused) => {
            true
        }
        ForwardError::Failed(CallError::Remote(remote)) => {
            remote.status.as_deref() == Some("SERVICE_UNAVAILABLE")
                && remote
                    .message
                    .as_deref()
                    .is_some_and(|message| message.ends_with(NOT_OWNER_MARK))
        }
        _ => false,
    };
    // ALLOC: one message for the failed transport call, used by existing callers.
    let reason = format!("the owner could not be asked to refresh: {error:?}");
    if unavailable {
        RefreshFailure::Unavailable(reason)
    } else {
        RefreshFailure::Failed(reason)
    }
}
