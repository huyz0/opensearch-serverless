//! A stock primary held here sending one replica phase to one copy, tried
//! again as Java's `ReplicationOperation` tries it (`RetryableAction`): a
//! copy that refused it for load (a circuit breaker, a rejected execution)
//! or could not be reached (a connect failure) is asked again after a
//! random delay up to a bound that doubles from
//! `indices.replication.initial_retry_backoff_bound` (50 ms), for
//! `indices.replication.retry_timeout` (60 s) at most, while the copy is
//! still in the primary's replication group. Any other failure, or the
//! last one, is the copy's answer. A copy that left the group is answered
//! `IndexShardClosedException`, which no shard info counts; a primary that
//! closed meanwhile fails the whole operation as `RetryOnPrimaryException`,
//! and no copy is failed for it, as Java's `PrimaryShardClosedException`.

use std::hash::BuildHasher;
use std::time::{Duration, Instant};

use oss_stock_cluster_state::ClusterState;
use oss_stock_wire::bulk::ReplicaResponse;
use oss_stock_wire::shard::ShardId;
use oss_transport::client::CallError;
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::exception_fields::CONNECT_TRANSPORT;
use oss_transport::stream::Input;

use super::super::data_plane::time_value;
use super::super::shard_actions::refuse;
use super::primary_group::Target;
use super::shards::{StockShards, lock};

/// `indices.replication.retry_timeout` and its default.
const RETRY_TIMEOUT: (&str, Duration) =
    ("indices.replication.retry_timeout", Duration::from_secs(60));
/// `indices.replication.initial_retry_backoff_bound` and its default.
const INITIAL_BOUND: (&str, Duration) = (
    "indices.replication.initial_retry_backoff_bound",
    Duration::from_millis(50),
);
/// `CircuitBreakingException`'s registry id.
const CIRCUIT_BREAKING: i32 = 133;
/// The stream's key for `OpenSearchRejectedExecutionException`.
const REJECTED: i32 = 18;

/// How long a replica phase is tried, and its first delay's bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Retry {
    pub(super) timeout: Duration,
    pub(super) initial_bound: Duration,
}

/// The cluster's retry settings in `state`, a transient one over a
/// persistent one, each default when unset or unreadable.
pub(super) fn retry_of(state: Option<&ClusterState>) -> Retry {
    let read = |(key, default): (&str, Duration)| {
        state
            .and_then(|s| {
                let m = &s.metadata;
                m.transient_settings
                    .get(key)
                    .or_else(|| m.persistent_settings.get(key))
            })
            .and_then(time_value)
            .unwrap_or(default)
    };
    Retry {
        timeout: read(RETRY_TIMEOUT),
        // A zero bound would never wait: Java requires at least 10 ms.
        initial_bound: read(INITIAL_BOUND).max(Duration::from_millis(10)),
    }
}

/// Whether a replica phase that failed with `e` is tried again: Java's
/// `shouldRetry` takes a `CircuitBreakingException`, an
/// `OpenSearchRejectedExecutionException` or a `ConnectTransportException`
/// (its node not connected or disconnected included) as the cause.
pub(super) fn retryable(e: &CallError) -> bool {
    match e {
        // A handshake with the wrong node or version is a connect failure
        // in Java too; a reset or closed socket is `NodeDisconnected`.
        CallError::Refused
        | CallError::Unreached
        | CallError::Busy
        | CallError::WrongPeer(_)
        | CallError::OtherVersion(_) => true,
        CallError::Io(kind) => matches!(
            kind,
            std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::UnexpectedEof
                | std::io::ErrorKind::NotConnected
        ),
        CallError::Remote(e) => match e.root().kind {
            Some(ExceptionKind::OpenSearch(id)) => {
                id == CIRCUIT_BREAKING || CONNECT_TRANSPORT.contains(&id)
            }
            Some(ExceptionKind::Jdk(id)) => id == REJECTED,
            _ => false,
        },
        _ => false,
    }
}

/// The bound of the delay after `bound`: twice it, at most `cap` (Java
/// caps it at `Integer.MAX_VALUE` ms; the retry timeout caps every wait
/// here anyway).
pub(super) fn next_bound(bound: Duration, cap: Duration) -> Duration {
    bound.saturating_mul(2).min(cap.max(bound))
}

/// Where a copy stands for the primary sending to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Standing {
    /// Still in the primary's replication group.
    Tracked,
    /// No longer in it.
    Untracked,
    /// No primary of the shard is held here any more.
    NoPrimary,
}

/// The delay before the next try: random up to `bound`, at least 1 ms
/// (`RetryableAction`'s `Randomness.get().nextInt(bound) + 1`).
pub(super) fn delay(bound: Duration, attempt: u32) -> Duration {
    let millis = u64::try_from(bound.as_millis()).unwrap_or(u64::MAX).max(1);
    let random = std::collections::hash_map::RandomState::new().hash_one(attempt);
    Duration::from_millis(random.checked_rem(millis).unwrap_or(0).saturating_add(1))
}

/// A failed call, as the exception the primary records.
pub(super) fn exception(e: CallError) -> RemoteException {
    match e {
        CallError::Remote(e) => e,
        // ALLOC: one message a copy whose node did not answer.
        other => refuse::illegal_state(format!("the replica's node did not answer: {other:?}")),
    }
}

impl StockShards {
    /// Sends `body`, `action`'s replica phase, to `target`, a copy of
    /// `shard`, until `deadline`, tried again as the module says.
    pub(super) fn send(
        &self,
        (shard, action): (&ShardId, &'static str),
        target: &Target,
        body: &[u8],
        deadline: Instant,
    ) -> Result<ReplicaResponse, RemoteException> {
        let start = Instant::now();
        let retry = retry_of(self.recoveries.committed.get().as_deref());
        let give_up = start
            .checked_add(retry.timeout)
            .unwrap_or(deadline)
            .min(deadline);
        let mut bound = retry.initial_bound;
        let mut attempt = 0_u32;
        loop {
            let failed = match self.call_once(action, target, body, deadline) {
                Ok(answer) => {
                    return ReplicaResponse::read(&mut Input::new(&answer))
                        .map_err(|e| refuse::malformed(&e));
                }
                // A node the state does not list is not tried again, as
                // Java's proxy answers `NoNodeAvailableException` for it.
                Err(None) => return Err(exception(CallError::Unreached)),
                Err(Some(e)) => e,
            };
            let wait = delay(bound, attempt);
            // Java retries while the timeout has not passed; here a try is
            // made only if it starts before it, one delay earlier.
            let in_time = Instant::now()
                .checked_add(wait)
                .is_some_and(|at| at < give_up);
            if !retryable(&failed) || !in_time {
                return Err(exception(failed));
            }
            self.standing(shard, target).cut(shard)?;
            oss_obs::debug!(
                "stock replica phase tried again",
                index = shard.index.name.as_str(),
                shard = shard.id,
                allocation_id = target.allocation_id.as_str(),
                attempt = attempt
            );
            std::thread::sleep(wait);
            // Cancelled meanwhile (`PendingReplicationActions`): not sent.
            self.standing(shard, target).cut(shard)?;
            bound = next_bound(bound, retry.timeout);
            attempt = attempt.saturating_add(1);
        }
    }

    fn call_once(
        &self,
        action: &'static str,
        target: &Target,
        body: &[u8],
        deadline: Instant,
    ) -> Result<Vec<u8>, Option<CallError>> {
        let state = self.recoveries.committed.get();
        let node = state
            .as_ref()
            .and_then(|s| s.nodes.nodes.get(&target.node_id))
            .ok_or(None)?;
        self.recoveries
            .peers
            .call(node, action, body, deadline)
            .map_err(Some)
    }

    /// Where `target` stands for the primary of `shard` held here, in the
    /// newest state this member applied: a copy that left the group, or
    /// whose primary closed, has its pending tries cancelled
    /// (`PendingReplicationActions`).
    pub(super) fn standing(&self, shard: &ShardId, target: &Target) -> Standing {
        let Some(slot) = self.slot(shard) else {
            return Standing::NoPrimary;
        };
        let state = self.recoveries.committed.get();
        let mut held = lock(&slot);
        held.with_primary(|_, group| {
            if let Some(state) = state.as_deref() {
                group.follow(state, shard);
            }
            let tracked = group
                .targets()
                .0
                .iter()
                .any(|t| t.allocation_id == target.allocation_id);
            if tracked {
                Standing::Tracked
            } else {
                Standing::Untracked
            }
        })
        .unwrap_or(Standing::NoPrimary)
    }
}

impl Standing {
    /// `Ok` while tracked; otherwise the answer a cancelled try gives
    /// (`IndexShardClosedException`, or `PrimaryShardClosedException` as
    /// the operation's `RetryOnPrimaryException`).
    fn cut(self, shard: &ShardId) -> Result<(), RemoteException> {
        match self {
            Self::Tracked => Ok(()),
            Self::Untracked => Err(refuse::left_group(shard)),
            Self::NoPrimary => Err(refuse::primary_closed(shard)),
        }
    }
}
