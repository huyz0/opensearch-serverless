//! The exceptions a shard-level action answers with, each the one a Java
//! data node throws in the same case, so the coordinator retries, fails the
//! item or reports the shard as it would for a Java copy.

use oss_stock_wire::exception::WireException;
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::{ExceptionKind, RemoteException, ids};
use oss_transport::stream::Output;

/// `ShardNotFoundException`'s registry id.
const SHARD_NOT_FOUND: i32 = 11;
/// `VersionConflictEngineException`'s registry id.
const VERSION_CONFLICT: i32 = 52;
/// `ReplicationOperation.RetryOnPrimaryException`'s registry id.
const RETRY_ON_PRIMARY: i32 = 117;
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

/// `ShardNotFoundException(shardId)`: no copy of the shard here.
pub(crate) fn not_held(shard: &ShardId) -> RemoteException {
    not_held_named(&shard.index.name, shard.id)
}

/// As [`not_held`], from the index name and shard number.
pub(crate) fn not_held_named(index: &str, shard: i32) -> RemoteException {
    exception(
        ExceptionKind::OpenSearch(SHARD_NOT_FOUND),
        // ALLOC: one message per refused request.
        format!("no such shard [{index}][{shard}]"),
    )
}

/// `ShardNotFoundException` for a request sent to another copy, or under
/// another primary term, than the one held: the words of
/// `TransportReplicationAction.AsyncPrimaryAction`.
pub(crate) fn other_copy(asked: &str, term: i64, held: &str, held_term: i64) -> RemoteException {
    let message = if asked == held {
        // ALLOC: one message per refused request.
        format!("expected allocation id [{asked}] with term [{term}] but found [{held_term}]")
    } else {
        // ALLOC: one message per refused request.
        format!("expected allocation id [{asked}] but found [{held}]")
    };
    exception(ExceptionKind::OpenSearch(SHARD_NOT_FOUND), message)
}

/// `RetryOnPrimaryException`: the primary phase sent to a replica copy.
pub(crate) fn not_primary(shard: &ShardId) -> RemoteException {
    exception(
        ExceptionKind::OpenSearch(RETRY_ON_PRIMARY),
        // ALLOC: one message per refused request.
        format!(
            "actual shard is not a primary [{}][{}]",
            shard.index.name, shard.id
        ),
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

/// `UnavailableShardsException`, a shard's request that found no primary
/// before its timeout.
pub(crate) fn unavailable(message: String) -> RemoteException {
    exception(ExceptionKind::OpenSearch(UNAVAILABLE_SHARDS), message)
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

/// `e` as a Java exception set on `shard` (`setShard`) writes it: its
/// metadata names the index, the shard and the index's uuid, which a Java
/// coordinator's REST answer shows as `index`, `shard` and `index_uuid`.
/// Only an exception of no own fields and no cause is so written; another
/// is left as it is.
pub(crate) fn on_shard(e: RemoteException, shard: &ShardId) -> WireException {
    let Some(ExceptionKind::OpenSearch(id)) = e.kind else {
        return WireException::new(e);
    };
    if e.cause.is_some() || !e.complete || !ids::NO_OWN_FIELDS.contains(&id) {
        return WireException::new(e);
    }
    // ALLOC: one exception's bytes a failed item, about its message's length.
    let mut raw = Vec::new();
    let mut out = Output::new(&mut raw, usize::MAX);
    let written = (|| -> Result<(), oss_transport::WireError> {
        out.bool(true)?;
        out.vint(0)?;
        out.vint(id)?;
        out.optional_string(e.message.as_deref())?;
        // No cause, stack frames, suppressed exceptions or headers.
        out.bool(false)?;
        out.count(0)?;
        out.count(0)?;
        out.count(0)?;
        // ALLOC: the shard's number as text, once a failed item.
        let number = shard.id.to_string();
        let metadata = [
            ("opensearch.index", shard.index.name.as_str()),
            ("opensearch.shard", number.as_str()),
            ("opensearch.index_uuid", shard.index.uuid.as_str()),
        ];
        out.count(metadata.len())?;
        for (key, value) in metadata {
            out.string(key)?;
            out.count(1)?;
            out.string(value)?;
        }
        Ok(())
    })();
    match written {
        Ok(()) => WireException { exception: e, raw },
        Err(_) => WireException::new(e),
    }
}

/// The conflict the writer gave for document `id` of `shard`, with Java's
/// words (`[id]: version conflict, ...`, which the writer's already are)
/// and set on its shard as a Java engine's is.
pub(crate) fn conflict_on(shard: &ShardId, id: &str, why: &str) -> WireException {
    let prefixed = why
        .strip_prefix('[')
        .and_then(|rest| rest.strip_prefix(id))
        .is_some_and(|rest| rest.starts_with("]: "));
    // ALLOC: one message per failed item.
    let words = if prefixed {
        why.to_owned()
    } else {
        format!("[{id}]: version conflict, {why}")
    };
    on_shard(conflict(words), shard)
}
