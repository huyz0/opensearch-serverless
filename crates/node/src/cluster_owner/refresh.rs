//! Distinguishes failed refresh work from an owner that could not serve it,
//! asks an owner for a migration's count, and asks a node to prepare a
//! shard for a hand-over.

use oss_transport::actions::migrate::{
    CountRequest, CountResponse, IdsRequest, IdsResponse, PageDoc,
};
use oss_transport::actions::placement::{PrepareRequest, PrepareResponse};
use oss_transport::actions::tail::ShardRef;
use oss_transport::actions::write::BulkRequest;
use oss_transport::client::CallError;
use oss_writer::bulk::IndexInfo;

use crate::forward::ForwardError;
use crate::push_link::Leases;
use crate::writer::{PrepareOutcome, RefreshFailure};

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

    /// Asks `node` to seal `shard` of `index`, which it holds, or to lift
    /// its seal, waiting at most `wait`.
    pub(super) fn ask_seal(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        sealed: bool,
        wait: std::time::Duration,
    ) -> Result<(), crate::writer::OpenRefused> {
        use oss_transport::actions::slot_seal::{SealRequest, SealResponse};
        let number = i32::try_from(shard)
            // ALLOC: error path; one message.
            .map_err(|_| "a shard number past the wire's range".to_owned())?;
        let request = SealRequest {
            parent: oss_transport::stream::TaskId::default(),
            shard: ShardRef {
                // ALLOC: two bounded index identifiers.
                index_name: index.name.clone(),
                index_uuid: index.uuid.clone(),
                shard: number,
            },
            sealed,
        };
        match self.send.seal(node, &request, wait) {
            Ok(SealResponse::Done) => Ok(()),
            Ok(SealResponse::Refused { reason, holder }) => Err(crate::writer::OpenRefused {
                // ALLOC: error path; one message.
                reason: format!("[{node}] did not seal: {reason}"),
                holder,
            }),
            // ALLOC: error path; one message.
            Err(e) => Err(format!("[{node}] could not be asked to seal: {e:?}").into()),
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

impl<S: IndexSource, L: Leases, B: BulkSend> ClusterRoutes<S, L, B> {
    /// Asks `node` to prepare `shard` for this node's hand-over at `term`
    /// and `generation`, carrying `readers`.
    pub(super) fn ask_prepare(
        &self,
        node: &str,
        (index_name, index_uuid): (&str, &str),
        shard: u32,
        (term, generation): (i64, i64),
        readers: Vec<String>,
    ) -> PrepareOutcome {
        let Ok(number) = i32::try_from(shard) else {
            return PrepareOutcome::Failed("a shard number past the wire's range".to_owned());
        };
        let request = PrepareRequest {
            parent: oss_transport::stream::TaskId::default(),
            shard: ShardRef {
                // ALLOC: one request's strings.
                index_name: index_name.to_owned(),
                index_uuid: index_uuid.to_owned(),
                shard: number,
            },
            // ALLOC: as above.
            from: self.self_id.clone(),
            term,
            generation,
            readers: crate::prepare_handler::readers_to_carry(readers, node, &self.self_id),
        };
        match self.send.prepare(node, &request) {
            Ok(PrepareResponse {
                ephemeral_id: Some(id),
                refused: None,
            }) => PrepareOutcome::Ready(id),
            Ok(PrepareResponse { refused, .. }) => PrepareOutcome::Refused(
                // ALLOC: error path; one message.
                refused.unwrap_or_else(|| "the node did not prepare the shard".to_owned()),
            ),
            Err(ForwardError::Failed(CallError::Remote(e))) if e.is_action_not_found() => {
                PrepareOutcome::Unsupported
            }
            // ALLOC: error path; one message.
            Err(e) => PrepareOutcome::Failed(format!("{e:?}")),
        }
    }
}
