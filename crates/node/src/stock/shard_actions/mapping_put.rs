//! A dynamic mapping update, as a Java primary makes one: the fields a
//! write maps for the first time go to the elected cluster manager as
//! `indices:admin/mapping/auto_put` (`MappingUpdatedAction`), and the write
//! waits until this node's settled state holds them before it is logged.
//!
//! The manager answers once its publication is applied, or its publish
//! timeout passed, so its answer alone does not say this node holds the
//! fields: the grower checks the mapping the settled state gives the index,
//! waiting for the next settled state while it lacks them, and asks again
//! when a newer state still lacks them, as Java re-executes the write and
//! asks again. A manager that is gone, not yet elected or no longer the
//! manager is asked again once a newer state settles, as Java's
//! `TransportClusterManagerNodeAction` retries, for at most
//! [`DYNAMIC_TIMEOUT`] before one takes the update.
//!
//! The settled mapping holds the update once it names every field the
//! write added, whatever the type it gives one: the write is then sent to
//! the writer again, whose shard takes it only once the cluster maps each
//! field with the type it parsed ([`super::grow`]), rather than the grower
//! judging a type the manager chose, which another write may have set
//! first. The wait ends at the deadline the shard request gives
//! (its `timeout`), as Java's cluster state observer does.

use std::collections::HashSet;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use oss_transport::client::CallError;
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::Output;
use oss_writer::mapping::Mapping;

use super::super::data_plane::Settled;

/// The action a primary sends its new fields to the manager as.
pub(crate) const AUTO_PUT: &str = "indices:admin/mapping/auto_put";
/// `indices.mapping.dynamic_timeout`'s default: how long the manager may
/// take, and how long a write waits for its fields.
pub(crate) const DYNAMIC_TIMEOUT: Duration = Duration::from_secs(30);
/// `indices.mapping.max_in_flight_updates`' default: the updates asked of
/// the manager at once; more wait for a turn.
pub(crate) const MAX_IN_FLIGHT: usize = 10;
/// How often a waiting write looks at whether the node is stopping.
const STOP_POLL: Duration = Duration::from_millis(100);

/// `TimeValue`'s unit ordinals.
const SECONDS: u8 = 3;
const MILLISECONDS: u8 = 2;
/// `IndicesOptions.WildcardStates` ordinals: `OPEN`, `CLOSED`.
const OPEN: u8 = 0;
const CLOSED: u8 = 1;

/// Registry ids of the exceptions a grower answers or reads.
const CLUSTER_MANAGER_NOT_DISCOVERED: i32 = 3;
const NODE_CLOSED: i32 = 9;
const INDEX_NOT_FOUND: i32 = 16;
const MAPPER: i32 = 37;
const FAILED_TO_COMMIT: i32 = 140;
const NOT_CLUSTER_MANAGER: i32 = 144;
/// The stream's keys for `IllegalArgumentException`, `IllegalStateException`.
const ILLEGAL_ARGUMENT: i32 = 6;
const ILLEGAL_STATE: i32 = 14;

/// Writes the `PutMappingRequest` a Java primary sends after its parent
/// task id: the manager timeout, an acknowledgement timeout of zero, no
/// index names, `IndicesOptions.fromOptions(false, false, true, true)`,
/// the addition as `{"_doc":...}`, the concrete index, an empty origin and
/// not the write index only.
///
/// # Errors
///
/// The request larger than `out` takes.
pub(crate) fn request(
    out: &mut Output<'_>,
    index: &str,
    uuid: &str,
    addition: &Mapping,
) -> Result<(), oss_transport::WireError> {
    let seconds = i64::try_from(DYNAMIC_TIMEOUT.as_secs()).unwrap_or(i64::MAX);
    out.zlong(seconds)?;
    out.byte(SECONDS)?;
    out.zlong(0)?;
    out.byte(MILLISECONDS)?;
    // No index names: a null array.
    out.vint(0)?;
    // No options; wildcards expand to open and closed indices.
    out.vint(0)?;
    out.vint(2)?;
    out.vint(i32::from(OPEN))?;
    out.vint(i32::from(CLOSED))?;
    // ALLOC: the addition's text, bounded by the field limit.
    let source = format!("{{\"_doc\":{}}}", addition.to_json());
    out.string(&source)?;
    out.bool(true)?;
    out.string(index)?;
    out.string(uuid)?;
    out.bool(true)?;
    out.string("")?;
    out.bool(false)
}

/// What a grower reads of the cluster as this node has applied it.
pub(crate) trait Cluster: Send + Sync {
    /// The elected manager, when there is one.
    fn manager(&self) -> Option<DiscoveryNode>;

    /// The mapping the last settled state gives the index `index` of uuid
    /// `uuid`; `None` when no such index is in it.
    fn mapping(&self, index: &str, uuid: &str) -> Option<Arc<Mapping>>;
}

/// Sends a mapping update to a manager.
pub(crate) trait Put: Send + Sync {
    /// Sends `body` as [`AUTO_PUT`] to `to`, answered by `deadline`, or
    /// given up once `give_up` says so.
    ///
    /// # Errors
    ///
    /// The call failing.
    fn put(
        &self,
        to: &DiscoveryNode,
        body: &[u8],
        deadline: Instant,
        give_up: &dyn Fn() -> bool,
    ) -> Result<(), CallError>;
}

/// Whether the node is stopping.
pub(crate) type Stopping = Arc<dyn Fn() -> bool + Send + Sync>;

/// Why a write's new fields are not in the cluster's mapping.
#[derive(Debug)]
pub(crate) enum GrowError {
    /// Refused, by the mapping this node holds or by the manager: the
    /// items that brought the fields fail with it.
    Refused(RemoteException),
    /// No manager took the update before the deadline; the last failure
    /// to reach one, if any.
    NoManager(Option<String>),
    /// The update was taken, but this node's state did not hold the fields
    /// before the deadline.
    TimedOut,
    /// The node is stopping.
    Closing,
}

impl GrowError {
    /// The exception a Java primary fails the items with.
    pub(crate) fn exception(&self) -> RemoteException {
        match self {
            Self::Refused(e) => e.clone(),
            Self::NoManager(last) => exception(
                ExceptionKind::OpenSearch(CLUSTER_MANAGER_NOT_DISCOVERED),
                last.as_deref()
                    .unwrap_or("no cluster manager took the dynamic mapping update"),
            ),
            Self::TimedOut => exception(
                ExceptionKind::OpenSearch(MAPPER),
                "timed out while waiting for a dynamic mapping update",
            ),
            Self::Closing => exception(
                ExceptionKind::OpenSearch(NODE_CLOSED),
                "the node is closing",
            ),
        }
    }
}

/// Whether `held` names every field, multi-field and object of
/// `addition`, whatever their types.
pub(crate) fn names_all(held: &Mapping, addition: &Mapping) -> bool {
    let names = |m: &Mapping| {
        // ALLOC: the names of a mapping's fields and objects, bounded by the field limit.
        let mut out: HashSet<String> = m.leaves().into_iter().map(|(name, _)| name).collect();
        m.root().walk("", &mut |name, _| {
            out.insert(name.to_owned());
        });
        out
    };
    names(addition).is_subset(&names(held))
}

/// A `MapperException` with `message`, as a Java primary fails a write
/// whose fields the cluster maps otherwise.
pub(crate) fn mapper(message: &str) -> RemoteException {
    exception(ExceptionKind::OpenSearch(MAPPER), message)
}

fn exception(kind: ExceptionKind, message: &str) -> RemoteException {
    RemoteException {
        kind: Some(kind),
        // ALLOC: one message a failed update.
        message: Some(message.to_owned()),
        complete: true,
        ..RemoteException::default()
    }
}

/// The last settled version, and a wake for each newer one.
#[derive(Default)]
struct Seen {
    version: Mutex<i64>,
    newer: Condvar,
}

impl Seen {
    fn lock(&self) -> MutexGuard<'_, i64> {
        self.version.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn note(&self, version: i64) {
        let mut seen = self.lock();
        if version > *seen {
            *seen = version;
            self.newer.notify_all();
        }
    }
}

/// The updates in flight to the manager, at most [`MAX_IN_FLIGHT`].
#[derive(Default)]
struct Turns {
    taken: Mutex<usize>,
    freed: Condvar,
}

/// Puts a write's new fields through the cluster manager.
pub(crate) struct AutoPut {
    cluster: Arc<dyn Cluster>,
    put: Arc<dyn Put>,
    seen: Arc<Seen>,
    turns: Turns,
    stopping: Stopping,
}

impl AutoPut {
    /// A grower told of each state `settled` settles, stopping once
    /// `stopping` says the node is. It subscribes once, for the node's life.
    pub(crate) fn new(
        cluster: Arc<dyn Cluster>,
        put: Arc<dyn Put>,
        settled: &Settled,
        stopping: Stopping,
    ) -> Self {
        let seen = Arc::new(Seen::default());
        let told = Arc::clone(&seen);
        let now = settled.subscribe(Arc::new(move |version| told.note(version)));
        seen.note(now);
        Self {
            cluster,
            put,
            seen,
            turns: Turns::default(),
            stopping,
        }
    }

    /// Returns once the settled state's mapping of `index` (uuid `uuid`)
    /// names every field of `addition`; the caller then parses its writes
    /// again against that mapping. Waits until `until`, the shard
    /// request's deadline, and for a manager to take the update at most
    /// [`DYNAMIC_TIMEOUT`].
    ///
    /// # Errors
    ///
    /// The [`GrowError`] the items that brought the fields fail with.
    pub(crate) fn grow(
        &self,
        index: &str,
        uuid: &str,
        addition: &Mapping,
        until: Instant,
    ) -> Result<(), GrowError> {
        let now = Instant::now();
        let managed = now.checked_add(DYNAMIC_TIMEOUT).unwrap_or(now).min(until);
        let mut taken = false;
        let mut last = None;
        loop {
            let version = *self.seen.lock();
            if self.holds(index, uuid, addition)? {
                return Ok(());
            }
            // A cluster publishing often keeps the loop turning: the
            // deadlines end it all the same.
            let deadline = if taken { until } else { managed };
            if let Err(e) = self.left(deadline) {
                return Err(self.ended(e, taken, &mut last));
            }
            if let Some(manager) = self.cluster.manager() {
                match self.ask(&manager, index, uuid, addition, deadline) {
                    Ok(Asked::Taken) => taken = true,
                    Ok(Asked::Again(why)) => last = Some(why),
                    Err(e) => return Err(self.ended(e, taken, &mut last)),
                }
            }
            let deadline = if taken { until } else { managed };
            match self.newer_than(version, deadline) {
                Ok(()) => {}
                Err(e) => {
                    if self.holds(index, uuid, addition)? {
                        return Ok(());
                    }
                    return Err(self.ended(e, taken, &mut last));
                }
            }
        }
    }

    /// The failure a wait that ended with `e` answers: no manager when none
    /// took the update in time.
    fn ended(&self, e: GrowError, taken: bool, last: &mut Option<String>) -> GrowError {
        match e {
            GrowError::TimedOut if !taken => GrowError::NoManager(last.take()),
            other => other,
        }
    }

    /// Whether the settled mapping names every field of `addition`.
    fn holds(&self, index: &str, uuid: &str, addition: &Mapping) -> Result<bool, GrowError> {
        let Some(held) = self.cluster.mapping(index, uuid) else {
            return Err(GrowError::Refused(exception(
                ExceptionKind::OpenSearch(INDEX_NOT_FOUND),
                // ALLOC: one message a refused update.
                &format!("no such index [{index}]"),
            )));
        };
        Ok(names_all(&held, addition))
    }

    /// Asks `manager` for the update, in turn with the others in flight.
    fn ask(
        &self,
        manager: &DiscoveryNode,
        index: &str,
        uuid: &str,
        addition: &Mapping,
        deadline: Instant,
    ) -> Result<Asked, GrowError> {
        // ALLOC: one request a mapping update, bounded by the field limit.
        let mut body = Vec::new();
        request(
            &mut Output::new(&mut body, usize::MAX),
            index,
            uuid,
            addition,
        )
        .map_err(|e| GrowError::Refused(illegal_argument(&e.to_string())))?;
        let _turn = self.take_turn(deadline)?;
        let now = Instant::now();
        let call_until = now.checked_add(DYNAMIC_TIMEOUT).unwrap_or(now);
        let stopping = || (self.stopping)();
        match self.put.put(manager, &body, call_until, &stopping) {
            Ok(()) => Ok(Asked::Taken),
            Err(CallError::Remote(e)) if !retried(&e) => Err(GrowError::Refused(e)),
            Err(CallError::Remote(e)) => Ok(Asked::Again(again(&format!("{e:?}")))),
            Err(
                e
                @ (CallError::Refused | CallError::Unreached | CallError::Io(_) | CallError::Busy),
            ) => Ok(Asked::Again(again(&format!("{e:?}")))),
            Err(_) if stopping() => Err(GrowError::Closing),
            Err(CallError::Unauthorized(e)) => Err(GrowError::Refused(e)),
            Err(e) => Err(GrowError::Refused(illegal_state(&format!(
                "the dynamic mapping update failed: {e:?}"
            )))),
        }
    }

    fn take_turn(&self, deadline: Instant) -> Result<Turn<'_>, GrowError> {
        let mut taken = self
            .turns
            .taken
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while *taken >= MAX_IN_FLIGHT {
            let left = self.left(deadline)?;
            taken = self
                .turns
                .freed
                .wait_timeout(taken, left.min(STOP_POLL))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        *taken = taken.saturating_add(1);
        Ok(Turn(&self.turns))
    }

    /// Waits for a state settled after `version`, until `deadline`.
    fn newer_than(&self, version: i64, deadline: Instant) -> Result<(), GrowError> {
        let mut seen = self.seen.lock();
        while *seen <= version {
            let left = self.left(deadline)?;
            seen = self
                .seen
                .newer
                .wait_timeout(seen, left.min(STOP_POLL))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        Ok(())
    }

    /// The time left before `deadline`.
    fn left(&self, deadline: Instant) -> Result<Duration, GrowError> {
        if (self.stopping)() {
            return Err(GrowError::Closing);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            Err(GrowError::TimedOut)
        } else {
            Ok(left)
        }
    }
}

/// How an update asked of a manager ended, short of a failure.
enum Asked {
    /// The manager took it.
    Taken,
    /// To be asked again on a newer state, for the reason given.
    Again(String),
}

/// An update's place among those in flight, given back when dropped.
struct Turn<'a>(&'a Turns);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut taken = self.0.taken.lock().unwrap_or_else(PoisonError::into_inner);
        *taken = taken.saturating_sub(1);
        self.0.freed.notify_one();
    }
}

/// Why an update is asked again, kept for a failure that follows.
fn again(why: &str) -> String {
    oss_obs::warn!(
        "a dynamic mapping update is asked again on a newer state",
        error = why
    );
    // ALLOC: one reason a retried update.
    format!("the cluster manager could not be reached: {why}")
}

/// Whether Java asks again on a newer state after the manager answered
/// `e`: a manager node closing, as the sender retries, or a node no longer
/// the manager or failing to commit, as the manager's own action retries.
fn retried(e: &RemoteException) -> bool {
    matches!(
        e.root().kind,
        Some(ExceptionKind::OpenSearch(
            NODE_CLOSED | NOT_CLUSTER_MANAGER | FAILED_TO_COMMIT
        ))
    )
}

fn illegal_argument(message: &str) -> RemoteException {
    exception(ExceptionKind::Jdk(ILLEGAL_ARGUMENT), message)
}

fn illegal_state(message: &str) -> RemoteException {
    exception(ExceptionKind::Jdk(ILLEGAL_STATE), message)
}
