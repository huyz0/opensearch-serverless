//! Distinguishes failed refresh work from an owner that could not serve it,
//! and asks an owner for a migration's count.

use oss_transport::actions::migrate::{
    CountRequest, CountResponse, IdsRequest, IdsResponse, PageDoc,
};
use oss_transport::actions::tail::ShardRef;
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

    /// Asks `node` for the live root documents of a shard it holds.
    pub(super) fn ask_count(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        wait: std::time::Duration,
        open: bool,
    ) -> Result<u64, String> {
        let number = i32::try_from(shard).map_err(|_| "a shard number past the wire's range")?;
        let request = CountRequest {
            parent: oss_transport::stream::TaskId::default(),
            shard: ShardRef {
                // ALLOC: two bounded index identifiers.
                index_name: index.name.clone(),
                index_uuid: index.uuid.clone(),
                shard: number,
            },
            open,
        };
        match self.send.count(node, &request, wait) {
            Ok(CountResponse::Counted(n)) => Ok(n),
            // ALLOC: error path; one message.
            Ok(CountResponse::Refused(why)) => Err(format!("[{node}] did not count: {why}")),
            // ALLOC: error path; one message.
            Err(e) => Err(format!("[{node}] could not be asked to count: {e:?}")),
        }
    }

    /// Tells `node` that migration `id`'s record changed, by `action`:
    /// whether its run is there.
    pub(super) fn ask_nudge(
        &self,
        node: &str,
        action: &'static str,
        id: &str,
    ) -> Result<bool, String> {
        let request = oss_transport::actions::migrate::NudgeRequest {
            parent: oss_transport::stream::TaskId::default(),
            // ALLOC: one id, bounded by the route's check.
            id: id.to_owned(),
        };
        self.send
            .nudge(node, action, &request)
            .map(|answer| answer.running)
            // ALLOC: error path; one message.
            .map_err(|e| format!("[{node}] could not be told: {e:?}"))
    }

    /// Asks `node` for a page of `shard` of `index` after an id, waiting at
    /// most `wait`.
    pub(super) fn ask_ids(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        (after, max): (Option<&str>, u32),
        wait: std::time::Duration,
    ) -> Result<Vec<PageDoc>, String> {
        let number = i32::try_from(shard).map_err(|_| "a shard number past the wire's range")?;
        let request = IdsRequest {
            parent: oss_transport::stream::TaskId::default(),
            shard: ShardRef {
                // ALLOC: two bounded index identifiers.
                index_name: index.name.clone(),
                index_uuid: index.uuid.clone(),
                shard: number,
            },
            // ALLOC: one id, bounded by the write it came from.
            after: after.map(str::to_owned),
            max,
        };
        match self.send.ids(node, &request, wait) {
            Ok(IdsResponse::Page(page)) => Ok(page),
            // ALLOC: error path; one message.
            Ok(IdsResponse::Refused(why)) => Err(format!("[{node}] did not page: {why}")),
            // ALLOC: error path; one message.
            Err(e) => Err(format!("[{node}] could not be asked for a page: {e:?}")),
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
