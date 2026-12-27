//! `indices:data/write/bulk[s]`, the shard bulk a coordinator sends to the
//! node holding the primary, and `[s][p]`, its primary phase: both applied
//! by the shard's serverless writer; and `[s][r]`, which a hybrid or ebs
//! replica never takes.
//!
//! The writer makes the operations durable in the bucket (or its quorum
//! log) itself, and replica copies read them from there: the primary sends
//! no replica phase, so each answer's shard info says one copy written, one
//! successful, which is what happened.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_stock_wire::bulk::{
    BulkItemRequest, BulkItemResponse, BulkShardRequest, BulkShardResponse, DeleteRequest,
    DocWriteRequest, DocWriteResponse, IndexRequest, ItemFailure, RefreshPolicy, ResponseKind,
    ShardInfo, Target,
};
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::exception::WireException;
use oss_stock_wire::shard::ShardId;
use oss_transport::actions::write::{BulkOperation, BulkOutcome, UNASSIGNED_SEQ_NO};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

use super::grow::{self, Answer, Grow};
use super::{Member, hop};
use super::{Shards, refuse};

/// `Versions.MATCH_ANY`: no version condition.
const MATCH_ANY: i64 = -3;
/// `Versions.MATCH_DELETED`: what `op_type=create` may carry.
const MATCH_DELETED: i64 = -4;
/// `IndexRequest.UNSET_AUTO_GENERATED_TIMESTAMP`: an id the client chose.
const UNSET_AUTO_ID_TIMESTAMP: i64 = -1;
/// `VersionType.INTERNAL`.
const INTERNAL: u8 = 0;
/// `DocWriteRequest.OpType` ids.
const OP_INDEX: u8 = 0;
const OP_CREATE: u8 = 1;
const OP_UPDATE: u8 = 2;
const OP_DELETE: u8 = 3;
/// The longest a write waits for its mapping update, whatever its
/// request's timeout says, and the wait of a request with no timeout: the
/// bulk's default. A waiting write holds one of the write lane's threads.
const MAX_WAIT: Duration = Duration::from_secs(60);
/// `DocWriteResponse.Result` ordinals.
const CREATED: u8 = 0;
const UPDATED: u8 = 1;
const DELETED: u8 = 2;
const NOT_FOUND: u8 = 3;

/// The `[s][p]` handler.
pub(super) struct Primary {
    shards: Arc<dyn Shards>,
    grow: Option<Arc<dyn Grow>>,
}

impl Primary {
    pub(super) fn new(shards: Arc<dyn Shards>, member: &Member) -> Self {
        Self {
            shards,
            grow: member.grow.clone(),
        }
    }
}

impl Handler for Primary {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let concrete = BulkShardRequest::read_primary(&mut Input::new(request.message))
            .map_err(|e| refuse::malformed(&e))?;
        let shard = shard_of(&concrete.request)?;
        let copy = primary(self.shards.as_ref(), &shard)?;
        if copy.allocation_id != concrete.target_allocation_id
            || copy.primary_term != concrete.primary_term
        {
            return Err(refuse::other_copy(
                &concrete.target_allocation_id,
                concrete.primary_term,
                &copy.allocation_id,
                copy.primary_term,
            ));
        }
        let until = deadline(&concrete.request.header.timeout);
        let response = apply(
            (self.shards.as_ref(), self.grow.as_deref()),
            &shard,
            &concrete.request,
            until,
        )?;
        response.write(out).map_err(|e| refuse::malformed(&e))
    }
}

/// The `[s]` handler: the hop a coordinator's reroute phase sends to the
/// node holding the primary. A Java node takes it into its own reroute
/// phase: it waits for a cluster state as new as the one the request was
/// routed with, or sends the hop on to the primary's node, then runs its
/// primary phase against the copy it holds. This one waits, through
/// `hop`, for its own state to be as new as the one the request was routed
/// with, then applies the bulk to the primary held, with no allocation id
/// or term to check. It does not send on: a copy then not held or not
/// primary is refused with `NodeClosedException`, which the coordinator
/// retries on its next state, routed wherever that puts the primary.
pub(super) struct Reroute {
    shards: Arc<dyn Shards>,
    member: Member,
}

impl Reroute {
    pub(super) fn new(shards: Arc<dyn Shards>, member: Member) -> Self {
        Self { shards, member }
    }
}

impl Handler for Reroute {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let mut input = Input::new(request.message);
        let bulk = BulkShardRequest::read(&mut input).map_err(|e| refuse::malformed(&e))?;
        input
            .finish("a shard bulk")
            .map_err(|e| refuse::malformed(&e.into()))?;
        let shard = shard_of(&bulk)?;
        let until = deadline(&bulk.header.timeout);
        if let Err(refused) = primary(self.shards.as_ref(), &shard) {
            let Some(hop) = &self.member.hop else {
                return Err(refused);
            };
            hop.settled(&shard, bulk.header.routed_version, until)?;
            primary(self.shards.as_ref(), &shard).map_err(|_| hop::closed(&shard))?;
        }
        let grow = self.member.grow.as_deref();
        let response = apply((self.shards.as_ref(), grow), &shard, &bulk, until)?;
        response.write(out).map_err(|e| refuse::malformed(&e))
    }
}

/// The primary copy of `shard` this node holds: `ShardNotFoundException`
/// when it holds none, and the retryable refusal Java's primary phase gives
/// a replica.
pub(super) fn primary(
    shards: &dyn Shards,
    shard: &ShardId,
) -> Result<super::Copy, RemoteException> {
    let Some(copy) = shards.copy(shard) else {
        return Err(refuse::not_held(shard));
    };
    if !copy.primary {
        return Err(refuse::not_primary(shard));
    }
    Ok(copy)
}

/// The `[s][r]` handler: a hybrid or ebs replica reads its documents from
/// the bucket, so a replica phase reaching one is a routing error.
pub(super) struct Replica;

impl Handler for Replica {
    fn handle(&self, _: &Request<'_>, _: &mut Output<'_>) -> Result<(), RemoteException> {
        Err(refuse::illegal_state(
            "a hybrid or ebs replica takes no replica phase: it reads the primary's writes from the bucket"
                .to_owned(),
        ))
    }
}

/// The shard a bulk names.
fn shard_of(request: &BulkShardRequest) -> Result<ShardId, RemoteException> {
    match &request.header.target {
        Target::Full {
            shard: Some(shard), ..
        } => Ok(shard.clone()),
        _ => Err(refuse::unsupported(
            "a shard bulk with no resolved shard".to_owned(),
        )),
    }
}

/// Where an item went: to the writer at an operation's position, or
/// answered here.
enum Slot {
    Sent { item: i32, op_type: u8, at: usize },
    Answered(Box<BulkItemResponse>),
}

/// Applies `request` to `shard` through the writer, putting new fields
/// through `grow` by `until`, and builds the stock answer, an item at a
/// time in the request's order.
pub(super) fn apply(
    (shards, grow): (&dyn Shards, Option<&dyn Grow>),
    shard: &ShardId,
    request: &BulkShardRequest,
    until: Instant,
) -> Result<BulkShardResponse, RemoteException> {
    let index = &shard.index.name;
    // ALLOC: one slot and at most one operation per item of a request the
    // transport already bounded.
    let mut slots = Vec::with_capacity(request.items.len());
    let mut operations = Vec::with_capacity(request.items.len());
    for item in request.items.iter().flatten() {
        if let Some(done) = aborted(item) {
            slots.push(Slot::Answered(Box::new(done)));
            continue;
        }
        match operation(&item.request) {
            Ok((op_type, operation)) => {
                slots.push(Slot::Sent {
                    item: item.id,
                    op_type,
                    at: operations.len(),
                });
                operations.push(operation);
            }
            Err(why) => slots.push(Slot::Answered(Box::new(failed(
                index,
                item,
                refuse::unsupported(why),
            )))),
        }
    }
    let refresh = request.refresh != RefreshPolicy::None;
    let applied = grow::bulk(shards, grow, shard, &operations, (refresh, until))?;
    let forced = request.refresh == RefreshPolicy::Immediate && applied.refreshed;
    // ALLOC: one response per item.
    let mut items = Vec::with_capacity(slots.len());
    for slot in slots {
        items.push(match slot {
            Slot::Answered(done) => *done,
            Slot::Sent { item, op_type, at } => {
                let answer = applied.answers.get(at).ok_or_else(|| {
                    refuse::illegal_state(format!(
                        "the writer answered fewer operations than the {} sent",
                        at.saturating_add(1)
                    ))
                })?;
                match answer {
                    Answer::Applied(outcome) => {
                        item_response(shard, item, op_type, outcome, forced)
                    }
                    Answer::Failed(cause) => BulkItemResponse {
                        id: item,
                        op_type,
                        response: None,
                        failure: Some(failure(
                            index,
                            operations.get(at).map(|op| op.id.as_str()),
                            WireException::new(cause.clone()),
                        )),
                    },
                }
            }
        });
    }
    Ok(BulkShardResponse {
        shard_info: one_copy(),
        shard: shard.clone(),
        items,
        service_time_ewma_nanos: 0,
        node_queue_size: 0,
    })
}

/// When a write waiting for its mapping update gives up: the request's
/// timeout from now, at most [`MAX_WAIT`].
fn deadline(timeout: &TimeValue) -> Instant {
    let nanos_per: u64 = match timeout.unit {
        0 => 1,
        1 => 1_000,
        2 => 1_000_000,
        3 => 1_000_000_000,
        4 => 60_000_000_000,
        5 => 3_600_000_000_000,
        _ => 86_400_000_000_000,
    };
    let wait = u64::try_from(timeout.duration).map_or(MAX_WAIT, |count| {
        Duration::from_nanos(count.saturating_mul(nanos_per)).min(MAX_WAIT)
    });
    let now = Instant::now();
    now.checked_add(wait).unwrap_or(now)
}

/// An item a previous primary already failed as aborted: answered with
/// that failure again, as `BulkPrimaryExecutionContext` skips it.
fn aborted(item: &BulkItemRequest) -> Option<BulkItemResponse> {
    item.primary_response
        .as_ref()
        .filter(|r| r.failure.as_ref().is_some_and(|f| f.aborted))
        .cloned()
}

/// The writer's operation for one stock write, with its op type, or why
/// the writer cannot apply it.
fn operation(request: &DocWriteRequest) -> Result<(u8, BulkOperation<'static>), String> {
    match request {
        DocWriteRequest::Index(index) => index_operation(index),
        DocWriteRequest::Delete(delete) => delete_operation(delete).map(|op| (OP_DELETE, op)),
        DocWriteRequest::Update(update) => Err(format!(
            "[{}]: update is not served on a hybrid or ebs shard",
            update.id
        )),
    }
}

/// No version condition, or for a create the "must not exist" one a create
/// already is.
fn versioned(version: i64, version_type: u8, create: bool, id: &str) -> Result<(), String> {
    if version_type == INTERNAL && (version == MATCH_ANY || (create && version == MATCH_DELETED)) {
        return Ok(());
    }
    Err(format!(
        "[{id}]: versioned writes (version [{version}], version_type [{version_type}]) are not served on a hybrid or ebs shard; use if_seq_no and if_primary_term"
    ))
}

fn index_operation(request: &IndexRequest) -> Result<(u8, BulkOperation<'static>), String> {
    let Some(id) = &request.id else {
        return Err("an index request with no id".to_owned());
    };
    versioned(
        request.version,
        request.version_type,
        request.op_type == OP_CREATE,
        id,
    )?;
    if let Some(media) = request
        .content_type
        .as_ref()
        .filter(|m| !m.contains("json"))
    {
        return Err(format!(
            "[{id}]: a {media} source is not served on a hybrid or ebs shard"
        ));
    }
    let Ok(source) = std::str::from_utf8(&request.source) else {
        return Err(format!("[{id}]: the source is not UTF-8 JSON"));
    };
    let op_type = match request.op_type {
        OP_INDEX | OP_CREATE => request.op_type,
        other => return Err(format!("[{id}]: op type {other} in an index request")),
    };
    Ok((
        op_type,
        BulkOperation {
            // ALLOC: the id and source of one item, held until the writer answers.
            id: id.clone(),
            source: Cow::Owned(source.to_owned()),
            deletion: false,
            if_seq_no: request.if_seq_no,
            if_primary_term: request.if_primary_term,
            // A coordinator's retry of a create with an id it generated
            // overwrites what the first try wrote, as the engine's
            // append-only path does; any other create needs the id free.
            require_absent: op_type == OP_CREATE && !auto_id_retry(request),
            // ALLOC: as above.
            routing: request.routing.clone(),
        },
    ))
}

/// A retried write of a document whose id the coordinator generated.
fn auto_id_retry(request: &IndexRequest) -> bool {
    request.is_retry && request.auto_generated_timestamp != UNSET_AUTO_ID_TIMESTAMP
}

fn delete_operation(request: &DeleteRequest) -> Result<BulkOperation<'static>, String> {
    versioned(request.version, request.version_type, false, &request.id)?;
    Ok(BulkOperation {
        // ALLOC: the id of one item, held until the writer answers.
        id: request.id.clone(),
        source: Cow::Borrowed(""),
        deletion: true,
        if_seq_no: request.if_seq_no,
        if_primary_term: request.if_primary_term,
        require_absent: false,
        // ALLOC: as above.
        routing: request.routing.clone(),
    })
}

/// One copy written, one successful: the primary, durable in the bucket.
pub(super) fn one_copy() -> ShardInfo {
    ShardInfo {
        total: 1,
        successful: 1,
        failures: Vec::new(),
    }
}

fn op_type_of(request: &DocWriteRequest) -> u8 {
    match request {
        DocWriteRequest::Index(index) => index.op_type,
        DocWriteRequest::Update(_) => OP_UPDATE,
        DocWriteRequest::Delete(_) => OP_DELETE,
    }
}

fn id_of(request: &DocWriteRequest) -> Option<&str> {
    match request {
        DocWriteRequest::Index(index) => index.id.as_deref(),
        DocWriteRequest::Update(update) => Some(&update.id),
        DocWriteRequest::Delete(delete) => Some(&delete.id),
    }
}

/// An item refused before it reached the writer.
fn failed(index: &str, item: &BulkItemRequest, cause: RemoteException) -> BulkItemResponse {
    BulkItemResponse {
        id: item.id,
        op_type: op_type_of(&item.request),
        response: None,
        failure: Some(failure(
            index,
            id_of(&item.request),
            WireException::new(cause),
        )),
    }
}

fn failure(index: &str, id: Option<&str>, cause: WireException) -> ItemFailure {
    ItemFailure {
        // ALLOC: one index name and id per failed item.
        index: index.to_owned(),
        id: id.map(str::to_owned),
        cause,
        seq_no: UNASSIGNED_SEQ_NO,
        term: 0,
        aborted: false,
        source: 0,
    }
}

/// The stock answer to one operation the writer applied or refused.
fn item_response(
    shard: &ShardId,
    item: i32,
    op_type: u8,
    outcome: &BulkOutcome,
    forced_refresh: bool,
) -> BulkItemResponse {
    let index = &shard.index.name;
    if let Some(why) = &outcome.failure {
        let cause = if outcome.conflict {
            let cause = refuse::conflict_on(shard, why);
            return BulkItemResponse {
                id: item,
                op_type,
                response: None,
                failure: Some(failure(index, Some(&outcome.id), cause)),
            };
        } else if outcome.retryable {
            RemoteException::rejected(why)
        } else if why.ends_with(crate::cluster_owner::UNAVAILABLE_MARK) {
            // The writer's 503: no quorum of the shard's copies or zones,
            // as a Java primary answers a write it cannot replicate.
            // ALLOC: one message per failed item.
            refuse::unavailable(crate::cluster_owner::without_marks(why).to_owned())
        } else {
            // ALLOC: one message per failed item.
            refuse::unsupported(why.clone())
        };
        return BulkItemResponse {
            id: item,
            op_type,
            response: None,
            failure: Some(failure(index, Some(&outcome.id), WireException::new(cause))),
        };
    }
    let (kind, result) = if outcome.deletion {
        (
            ResponseKind::Delete,
            if outcome.found { DELETED } else { NOT_FOUND },
        )
    } else {
        (
            ResponseKind::Index,
            if outcome.created { CREATED } else { UPDATED },
        )
    };
    BulkItemResponse {
        id: item,
        op_type,
        response: Some(DocWriteResponse {
            kind,
            shard_info: one_copy(),
            // ALLOC: one id per item answered.
            id: outcome.id.clone(),
            version: outcome.version,
            seq_no: outcome.seq_no,
            primary_term: outcome.primary_term,
            forced_refresh,
            result,
            get: None,
        }),
        failure: None,
    }
}
