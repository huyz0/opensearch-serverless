//! A leadership's gateway fetches on the wire: the request each one sends
//! and the answer it reads back.

use oss_stock_allocation::gateway::retryable;
use oss_stock_allocation::{Fetch, FetchAnswer, FetchKind};
use oss_stock_wire::gateway::{BatchRequest, actions};
use oss_stock_wire::gateway::{NodeGatewayStartedShardsBatch, NodeStoreFilesMetadataBatch};
use oss_transport::exception::RemoteException;
use oss_transport::stream::{Input, TaskId};

/// The action and request of a fetch, written for the transport.
pub(crate) fn fetch_request(fetch: &Fetch) -> (&'static str, BatchRequest) {
    let action = match fetch.kind {
        FetchKind::Started => actions::STARTED_SHARDS_BATCH,
        FetchKind::Store => actions::SHARD_STORE_BATCH,
    };
    let request = BatchRequest {
        parent: TaskId::EMPTY,
        // ALLOC: the batch's shards, once per request sent.
        shards: fetch.shards.to_vec(),
    };
    (action, request)
}

/// What came back for `fetch`: its response bytes read as the fetch's
/// kind of answer, or the node's failure. Bytes that do not read are a
/// failure not asked again, as Java's handler failing to read a response
/// fails the call.
pub(crate) fn answer_of(fetch: &Fetch, response: Result<&[u8], &RemoteException>) -> FetchAnswer {
    let body = match response {
        Ok(body) => body,
        Err(cause) => {
            return FetchAnswer::Failed {
                retryable: retryable(cause),
            };
        }
    };
    let mut input = Input::new(body);
    let read = match fetch.kind {
        FetchKind::Started => {
            NodeGatewayStartedShardsBatch::read(&mut input).map(FetchAnswer::Started)
        }
        FetchKind::Store => NodeStoreFilesMetadataBatch::read(&mut input).map(FetchAnswer::Store),
    };
    read.unwrap_or_else(|error| {
        let error = error.to_string();
        oss_obs::warn!(
            "stock leader cannot read a gateway answer",
            node = fetch.node.as_str(),
            error = &error
        );
        FetchAnswer::Failed { retryable: false }
    })
}
