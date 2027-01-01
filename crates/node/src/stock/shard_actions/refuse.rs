//! The exceptions a shard-level action answers with, each the one a Java
//! data node throws in the same case, so the coordinator retries, fails the
//! item or reports the shard as it would for a Java copy.

use oss_stock_wire::exception::WireException;
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::{ExceptionKind, ExceptionShard, RemoteException, SetOn, ids};

/// `ShardNotFoundException`'s registry id.
const SHARD_NOT_FOUND: i32 = 11;
/// `VersionConflictEngineException`'s registry id.
const VERSION_CONFLICT: i32 = 52;
/// `ReplicationOperation.RetryOnPrimaryException`'s registry id.
const RETRY_ON_PRIMARY: i32 = 117;
/// `IndexShardClosedException`'s registry id.
const INDEX_SHARD_CLOSED: i32 = 41;
/// The stream's key for `IllegalArgumentException`.
const ILLEGAL_ARGUMENT: i32 = 6;
/// The stream's key for `IllegalStateException`.
const ILLEGAL_STATE: i32 = 14;

fn exception(kind: ExceptionKind, message: String) -> RemoteException {
    RemoteException {
        kind: Some(kind),
        message: Some(message),
        complete: true,
        ..RemoteException::default()
    }
}

/// `e` set on `shard` (`setShard`), as Java sets the exceptions a shard
/// raises: a Java coordinator's REST answer shows the shard as the error's
/// `index`, `shard` and `index_uuid`.
pub(crate) fn on(mut e: RemoteException, shard: &ShardId) -> RemoteException {
    e.set_on = Some(Box::new(SetOn::Shard(ExceptionShard {
        // ALLOC: one index name and uuid an exception set on its shard.
        index: shard.index.name.clone(),
        // ALLOC: as above.
        uuid: shard.index.uuid.clone(),
        shard: shard.id,
    })));
    e
}

/// `NodeClosedException(message)`: the one failure besides a lost
/// connection that a Java coordinator retries on a remote replication hop
/// (`ReroutePhase.performAction`, a remote primary). It waits for the
/// next cluster state and routes the request again, checking the index's
/// blocks itself, so its client gets the Java's own refusal of a write to
/// a closing or closed index (`cluster_block_exception`,
/// `index_closed_exception`) rather than an error of this node's.
pub(crate) fn retry_after_next_state(message: String) -> RemoteException {
    exception(ExceptionKind::OpenSearch(NODE_CLOSED), message)
}

/// `NodeClosedException`'s registry id.
const NODE_CLOSED: i32 = 9;

/// `ShardNotFoundException(shardId)`: no copy of the shard here, its
/// message Java's and the shard set on it.
pub(crate) fn not_held(shard: &ShardId) -> RemoteException {
    // ALLOC: one message per refused request.
    let e = exception(
        ExceptionKind::OpenSearch(SHARD_NOT_FOUND),
        "no such shard".to_owned(),
    );
    on(e, shard)
}

/// As [`not_held`], from a request's index name, uuid and shard number; a
/// request with no uuid sets Java's unknown one (`_na_`).
pub(crate) fn not_held_named(index: &str, uuid: Option<&str>, shard: i32) -> RemoteException {
    let mut e = exception(
        ExceptionKind::OpenSearch(SHARD_NOT_FOUND),
        // ALLOC: one message per refused request.
        "no such shard".to_owned(),
    );
    e.set_on = Some(Box::new(SetOn::Shard(ExceptionShard {
        // ALLOC: one index name and uuid a refused request.
        index: index.to_owned(),
        // ALLOC: as above.
        uuid: uuid.unwrap_or(UNKNOWN_UUID).to_owned(),
        shard,
    })));
    e
}

/// `Index.UNKNOWN_INDEX_UUID`.
const UNKNOWN_UUID: &str = "_na_";

/// `ShardNotFoundException` for a request sent to another copy, or under
/// another primary term, than the one held: the words of
/// `TransportReplicationAction.AsyncPrimaryAction`.
pub(crate) fn other_copy(
    shard: &ShardId,
    (asked, term): (&str, i64),
    (held, held_term): (&str, i64),
) -> RemoteException {
    let message = if asked == held {
        // ALLOC: one message per refused request.
        format!("expected allocation id [{asked}] with term [{term}] but found [{held_term}]")
    } else {
        // ALLOC: one message per refused request.
        format!("expected allocation id [{asked}] but found [{held}]")
    };
    on(
        exception(ExceptionKind::OpenSearch(SHARD_NOT_FOUND), message),
        shard,
    )
}

/// `RetryOnPrimaryException`: the primary phase sent to a replica copy.
pub(crate) fn not_primary(shard: &ShardId) -> RemoteException {
    on(
        exception(
            ExceptionKind::OpenSearch(RETRY_ON_PRIMARY),
            // ALLOC: one message per refused request.
            format!(
                "actual shard is not a primary [{}][{}]",
                shard.index.name, shard.id
            ),
        ),
        shard,
    )
}

/// `RetryOnPrimaryException` for a replication whose primary closed while
/// a replica phase was tried again (`PrimaryShardClosedException`, which
/// Java's `ReplicationOperation` answers as this): the whole operation is
/// retried on the new primary, and no copy is failed for it.
pub(crate) fn primary_closed(shard: &ShardId) -> RemoteException {
    on(
        exception(
            ExceptionKind::OpenSearch(RETRY_ON_PRIMARY),
            // ALLOC: one message per cut-short replication.
            format!(
                "primary shard [{}][{}] is closed",
                shard.index.name, shard.id
            ),
        ),
        shard,
    )
}

/// Whether `e` is [`primary_closed`]'s kind.
pub(crate) fn is_retry_on_primary(e: &RemoteException) -> bool {
    e.root().kind == Some(ExceptionKind::OpenSearch(RETRY_ON_PRIMARY))
}

/// `IndexShardClosedException("Replica left ReplicationGroup")`: a copy
/// whose tries were cut short as it left the primary's group, a shard not
/// available that no shard info counts.
pub(crate) fn left_group(shard: &ShardId) -> RemoteException {
    on(
        exception(
            ExceptionKind::OpenSearch(INDEX_SHARD_CLOSED),
            "Replica left ReplicationGroup".to_owned(),
        ),
        shard,
    )
}

/// `VersionConflictEngineException` with the writer's or reader's words.
pub(crate) fn conflict(message: String) -> RemoteException {
    exception(ExceptionKind::OpenSearch(VERSION_CONFLICT), message)
}

/// `IllegalArgumentException(message)`: what the engines do not serve,
/// named, or a document they refused.
pub(crate) fn unsupported(message: String) -> RemoteException {
    exception(ExceptionKind::Jdk(ILLEGAL_ARGUMENT), message)
}

/// `IllegalStateException(message)`.
pub(crate) fn illegal_state(message: String) -> RemoteException {
    exception(ExceptionKind::Jdk(ILLEGAL_STATE), message)
}

/// A request that did not decode, refused with the decoder's reason.
pub(crate) fn malformed(error: &oss_stock_wire::Error) -> RemoteException {
    // ALLOC: one message per refused request.
    unsupported(error.to_string())
}

/// The registry ids `TransportActions.isShardNotAvailableException` names:
/// shard not found, index not found, the illegal shard states (closed, not
/// started, the base), no shard available, unavailable shards.
const SHARD_NOT_AVAILABLE: [i32; 7] = [SHARD_NOT_FOUND, 16, 41, 97, 99, 130, 131];

/// Whether `e` says the copy is not available here, which fails a whole
/// shard request rather than an item of it.
pub(crate) fn shard_not_available(e: &RemoteException) -> bool {
    matches!(e.root().kind, Some(ExceptionKind::OpenSearch(id)) if SHARD_NOT_AVAILABLE.contains(&id))
}

/// `UnavailableShardsException`'s registry id.
const UNAVAILABLE_SHARDS: i32 = 131;
/// The stream's key for `OpenSearchRejectedExecutionException`.
const REJECTED: i32 = 18;

/// `UnavailableShardsException(shardId, message)`, a shard's request that
/// found no primary before its timeout: Java names the shard in front of
/// the message (`buildMessage`) and sets none on it.
pub(crate) fn unavailable(shard: &ShardId, message: &str) -> RemoteException {
    exception(
        ExceptionKind::OpenSearch(UNAVAILABLE_SHARDS),
        // ALLOC: one message per refused request.
        format!("[{}][{}] {message}", shard.index.name, shard.id),
    )
}

/// `e`, another node's exception, as one this node can write back: a
/// `RemoteTransportException` is taken off, as a Java node unwraps it, and
/// an exception of a kind the transport does not write is told as an
/// `IllegalStateException` with its message.
pub(crate) fn writable(e: &RemoteException) -> RemoteException {
    let mut e = e;
    for _ in 0..oss_transport::exception::MAX_DEPTH {
        match (&e.kind, e.cause.as_deref()) {
            (Some(ExceptionKind::OpenSearch(ids::REMOTE_TRANSPORT)), Some(cause)) => e = cause,
            _ => break,
        }
    }
    let written = match &e.kind {
        Some(ExceptionKind::Jdk(ILLEGAL_ARGUMENT | ILLEGAL_STATE | REJECTED)) => true,
        Some(ExceptionKind::OpenSearch(
            ids::SECURITY | ids::STATUS | ids::TRANSPORT | ids::ACTION_NOT_FOUND,
        )) => e.complete,
        Some(ExceptionKind::OpenSearch(id)) => ids::NO_OWN_FIELDS.contains(id) && e.complete,
        _ => false,
    };
    if written {
        // The cause is dropped: it may be of any kind.
        return RemoteException {
            cause: None,
            ..e.clone()
        };
    }
    let message = e.message.as_deref().unwrap_or("");
    // ALLOC: one message a passed-on failure.
    illegal_state(match &e.kind {
        Some(ExceptionKind::OpenSearch(id)) => format!("exception {id}: {message}"),
        Some(ExceptionKind::Jdk(key)) => format!("JDK exception {key}: {message}"),
        None => format!("an exception: {message}"),
    })
}

/// The writer's version conflict `why` on `shard`, written as a Java
/// engine writes its `VersionConflictEngineException`: the writer's words,
/// which start `[id]: version conflict, ` as Java's do, and the shard set
/// on it.
pub(crate) fn conflict_on(shard: &ShardId, why: &str) -> WireException {
    // ALLOC: one message per failed item.
    WireException::new(on(conflict(why.to_owned()), shard))
}
