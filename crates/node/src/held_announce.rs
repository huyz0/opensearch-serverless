//! What a reader does when a shard's writer changes: names to the new writer
//! the shards it has open (`internal:serverless/commit/held`), so that writer
//! pushes it their next commits, and keeps the commit each answer carries.
//!
//! A writer knows which readers have a shard open only in memory, from the
//! pushes they answered. After a crash, a restart or a move, the shard's new
//! writer knows none of them, and a reader that placement does not rank first
//! hears of no commit until it reopens the shard. A reader therefore keeps,
//! for each shard it has open, the writer it last told: the node write
//! routing sends the shard to, with that node's ephemeral id and the index's
//! uuid. A pass looks at the leases the node already holds and tells each
//! writer that is new for some of its shards, in one request for all of
//! them. A shard newly opened here is told the same way.
//!
//! A writer can still forget a reader it was told of: past its bound, or when
//! the reader's lease lapsed for a moment. So every [`REMIND_EVERY`] a pass
//! reminds each writer of the shards it was told, asking for no commits.
//!
//! No request reaches the store. Between reminders, a pass that finds the
//! writers' leases and the open shards as it last saw them does nothing
//! more. A writer a send fails to waits before the next, from
//! [`FIRST_WAIT`] doubling to [`MAX_WAIT`]; one that has no handler for the
//! action (a Java node) is counted as told, and the reader keeps what it has.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_blob::BlobStore;
use oss_cluster::placement::{ROLE_INGEST, ShardKey, has_role, owner};
use oss_format::NodeLease;
use oss_transport::actions::held::{HELD_ACTION, HeldRequest, HeldResponse, MAX_HELD_SHARDS};
use oss_transport::actions::tail::ShardRef;
use oss_transport::auth::{Authenticator, MAC_HEADER, identity};
use oss_transport::client::{Call, CallError, Client, PeerId};
use oss_transport::stream::{Input, Output};

use crate::departed::Departed;
use crate::push_link::Leases;
use crate::push_sender::LinkError;
use crate::search::SearchService;

/// How long a writer has to answer: its answer can carry 8 MiB of commits.
pub const SEND_TIMEOUT: Duration = Duration::from_secs(2);

/// The largest request: [`MAX_HELD_SHARDS`] shards, each with a name of at
/// most 255 characters and a uuid.
pub const MAX_REQUEST_BYTES: usize = 4 << 20;

/// How often each writer is reminded of the shards it was told.
pub const REMIND_EVERY: Duration = Duration::from_secs(60);

/// The wait after a writer's first failed send; each failure after doubles it.
pub const FIRST_WAIT: Duration = Duration::from_secs(1);

/// The longest wait before sending to a writer that failed again.
pub const MAX_WAIT: Duration = Duration::from_secs(60);

/// The most requests in flight at once, each on its own thread.
pub const MAX_PARALLEL: usize = 16;

/// Past this many told shards, those no longer open are forgotten at once
/// rather than at the next reminder.
const MAX_TOLD: usize = 4 * MAX_HELD_SHARDS;

/// The shards this node has open as a reader, and where a commit goes.
pub trait OpenShards: Send + Sync {
    /// Each open shard, with its index's uuid.
    fn open(&self) -> Vec<ShardRef>;
    /// Changes whenever a shard opens or closes.
    fn generation(&self) -> u64;
    /// Takes `commit`, which the shard's writer last published.
    fn take(&self, shard: &ShardRef, commit: &[u8]);
}

impl<S: BlobStore + 'static> OpenShards for SearchService<S> {
    fn open(&self) -> Vec<ShardRef> {
        let set = self.lock();
        // ALLOC: one entry an open shard, bounded by the open set.
        set.values()
            .map(|held| ShardRef {
                index_name: held.index.clone(),
                index_uuid: held.shard.meta.uuid.clone(),
                shard: i32::try_from(held.shard_no).unwrap_or(i32::MAX),
            })
            .collect()
    }

    fn generation(&self) -> u64 {
        self.lock().generation()
    }

    fn take(&self, shard: &ShardRef, commit: &[u8]) {
        if let Ok(number) = u32::try_from(shard.shard) {
            self.take_push(&shard.index_name, &shard.index_uuid, number, commit);
        }
    }
}

impl<T: OpenShards + ?Sized> OpenShards for Arc<T> {
    fn open(&self) -> Vec<ShardRef> {
        (**self).open()
    }

    fn generation(&self) -> u64 {
        (**self).generation()
    }

    fn take(&self, shard: &ShardRef, commit: &[u8]) {
        (**self).take(shard, commit);
    }
}

/// How a request reaches a writer.
pub trait HeldLink: Send + Sync {
    /// Sends `request` to the node of `lease`: its answer, or `None` when the
    /// node has no handler for the action.
    ///
    /// # Errors
    ///
    /// [`LinkError`] when the request did not reach the node, it failed
    /// there, or its answer could not be read.
    fn send(
        &self,
        lease: &NodeLease,
        request: &HeldRequest,
    ) -> Result<Option<HeldResponse>, LinkError>;
}

/// Which writer a shard was last told to, and the index's uuid then.
#[derive(Clone, PartialEq, Eq)]
struct Told {
    node: String,
    ephemeral: String,
    uuid: String,
}

/// A writer a send failed to: its ephemeral id, the failures in a row and
/// when it may be sent to again.
struct Waiting {
    ephemeral: String,
    failures: u32,
    until: Instant,
}

/// What the passes remember.
#[derive(Default)]
struct State {
    /// The writers' node and ephemeral ids at the last pass, sorted.
    writers: Vec<(String, String)>,
    /// The open set's generation at the last pass.
    generation: Option<u64>,
    /// For each shard, by index name and number, the writer told.
    told: BTreeMap<(String, i32), Told>,
    /// The writers a send failed to.
    waiting: BTreeMap<String, Waiting>,
    /// When a shard left untold, its writer waiting after a failure, may
    /// be told: until then a pass with nothing else changed does nothing.
    retry_at: Option<Instant>,
    /// When the writers were last reminded.
    reminded: Option<Instant>,
}

/// One request to make: the writer, whether it asks for commits, the shards.
type Job<'a> = (&'a NodeLease, bool, Vec<ShardRef>);

/// What a request came to.
type Answer = Result<Option<HeldResponse>, LinkError>;

/// Tells each shard's writer that this node has the shard open.
pub struct HeldAnnouncer<L, O, K> {
    leases: L,
    open: O,
    link: K,
    self_id: String,
    gone: Arc<Departed>,
    state: Mutex<State>,
}

impl<L: Leases, O: OpenShards, K: HeldLink> HeldAnnouncer<L, O, K> {
    /// An announcer for the node `self_id`, over `leases`, telling of what
    /// `open` holds through `link`.
    pub fn new(leases: L, open: O, link: K, self_id: &str) -> Self {
        Self {
            leases,
            open,
            link,
            // ALLOC: one id a node.
            self_id: self_id.to_owned(),
            gone: Arc::default(),
            state: Mutex::default(),
        }
    }

    /// Takes no node whose process announced it is leaving as a writer, as
    /// write routing does not.
    #[must_use]
    pub fn with_departed(mut self, gone: Arc<Departed>) -> Self {
        self.gone = gone;
        self
    }

    /// One pass at `now`: tells each writer new for a shard open here, and
    /// reminds every writer when a reminder is due. Gives how many requests
    /// it sent.
    pub fn pass(&self, now: Instant) -> usize {
        let leases = self.leases.current();
        // ALLOC: the live writers, at most the fleet's leases.
        let mut writers: Vec<&NodeLease> = leases
            .iter()
            .filter(|l| {
                !l.revoked && has_role(l, ROLE_INGEST) && !self.gone.is(&l.node_id, &l.ephemeral_id)
            })
            .collect();
        writers.sort_by(|a, b| (&a.node_id, &a.ephemeral_id).cmp(&(&b.node_id, &b.ephemeral_id)));
        let jobs = self.jobs(&writers, now);
        for wave in jobs.chunks(MAX_PARALLEL) {
            let answers: Vec<Answer> = std::thread::scope(|scope| {
                // ALLOC: one thread a request, at most MAX_PARALLEL.
                let running: Vec<_> = wave
                    .iter()
                    .map(|(lease, commits, shards)| {
                        scope.spawn(move || self.send(lease, *commits, shards))
                    })
                    .collect();
                running
                    .into_iter()
                    .map(|send| send.join().unwrap_or(Err(LinkError)))
                    .collect()
            });
            for ((lease, _, shards), answer) in wave.iter().zip(answers) {
                self.settle(lease, shards, answer, now);
            }
        }
        jobs.len()
    }

    /// The requests a pass makes.
    fn jobs<'a>(&self, writers: &[&'a NodeLease], now: Instant) -> Vec<Job<'a>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let same_writers = state.writers.len() == writers.len()
            && state
                .writers
                .iter()
                .zip(writers)
                .all(|((n, e), l)| *n == l.node_id && *e == l.ephemeral_id);
        if !same_writers {
            // ALLOC: the writers' ids, once a change of writers.
            state.writers = writers
                .iter()
                .map(|l| (l.node_id.clone(), l.ephemeral_id.clone()))
                .collect();
            let state = &mut *state;
            let live = &state.writers;
            state
                .waiting
                .retain(|node, w| live.iter().any(|(n, e)| n == node && *e == w.ephemeral));
        }
        let reminded = *state.reminded.get_or_insert(now);
        let remind = now.saturating_duration_since(reminded) >= REMIND_EVERY;
        if remind {
            state.reminded = Some(now);
        }
        let generation = self.open.generation();
        let same_open = state.generation == Some(generation);
        state.generation = Some(generation);
        if same_writers && same_open && !remind && state.retry_at.is_none_or(|at| now < at) {
            return Vec::new();
        }
        let open = self.open.open();
        if remind || state.told.len() > MAX_TOLD {
            // ALLOC: the open shards' keys, bounded by the open set.
            let keys: BTreeSet<(&str, i32)> = open
                .iter()
                .map(|s| (s.index_name.as_str(), s.shard))
                .collect();
            state
                .told
                .retain(|(index, shard), _| keys.contains(&(index.as_str(), *shard)));
        }
        state.retry_at = None;
        let mut due: BTreeMap<(String, bool), Vec<ShardRef>> = BTreeMap::new();
        for shard in open {
            // ALLOC: one key an open shard looked at.
            let key = (shard.index_name.clone(), shard.shard);
            let known = state
                .told
                .get(&key)
                .filter(|t| t.uuid == shard.index_uuid)
                .cloned();
            let writer = match known.clone() {
                // The writers have not changed: the one told still writes it.
                Some(told) if same_writers => told,
                _ => match self.writer_of(&shard, writers) {
                    Some(writer) => writer,
                    None => continue,
                },
            };
            let same = known.as_ref() == Some(&writer);
            if writer.node == self.self_id {
                // This node's own writer pushes to its reader directly.
                state.told.insert(key, writer);
                continue;
            }
            if same && !remind {
                continue;
            }
            if let Some(until) = state
                .waiting
                .get(&writer.node)
                .filter(|w| w.ephemeral == writer.ephemeral && now < w.until)
                .map(|w| w.until)
            {
                state.retry_at = Some(state.retry_at.map_or(until, |at| at.min(until)));
                continue;
            }
            if !same {
                state.told.remove(&key);
            }
            // ALLOC: one shard a request names, bounded by the open set.
            due.entry((writer.node, !same)).or_default().push(shard);
        }
        let mut jobs = Vec::new();
        for ((id, commits), shards) in due {
            let Some(lease) = writers.iter().find(|l| l.node_id == id) else {
                continue;
            };
            for chunk in shards.chunks(MAX_HELD_SHARDS) {
                // ALLOC: one request a writer, chunked at MAX_HELD_SHARDS.
                jobs.push((*lease, commits, chunk.to_vec()));
            }
        }
        jobs
    }

    /// The writer write routing sends `shard` to among `writers`.
    fn writer_of(&self, shard: &ShardRef, writers: &[&NodeLease]) -> Option<Told> {
        let ids = writers.iter().map(|l| l.node_id.as_str());
        let id = owner(ShardKey::new(&shard.index_name, shard.shard), ids)?;
        let lease = writers.iter().find(|l| l.node_id == id)?;
        Some(Told {
            node: lease.node_id.clone(),
            ephemeral: lease.ephemeral_id.clone(),
            uuid: shard.index_uuid.clone(),
        })
    }

    /// Sends one request.
    fn send(&self, lease: &NodeLease, commits: bool, shards: &[ShardRef]) -> Answer {
        let request = HeldRequest {
            // ALLOC: one request a writer new for some shards.
            from: self.self_id.clone(),
            shards: shards.to_vec(),
            commits,
        };
        self.link.send(lease, &request)
    }

    /// Takes the commits an answer carries and remembers the shards told,
    /// or makes the writer wait when the send failed.
    fn settle(&self, lease: &NodeLease, shards: &[ShardRef], answer: Answer, now: Instant) {
        let Ok(answer) = answer else {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let failures = state
                .waiting
                .get(&lease.node_id)
                .filter(|w| w.ephemeral == lease.ephemeral_id)
                .map_or(0, |w| w.failures);
            let wait = FIRST_WAIT
                .saturating_mul(2_u32.saturating_pow(failures))
                .min(MAX_WAIT);
            let until = now.checked_add(wait).unwrap_or(now);
            state.retry_at = Some(state.retry_at.map_or(until, |at| at.min(until)));
            // ALLOC: one entry a writer a send failed to, at most the fleet.
            state.waiting.insert(
                lease.node_id.clone(),
                Waiting {
                    ephemeral: lease.ephemeral_id.clone(),
                    failures: failures.saturating_add(1),
                    until,
                },
            );
            return;
        };
        if let Some(answer) = answer.filter(|a| a.commits.len() == shards.len()) {
            for (shard, commit) in shards.iter().zip(&answer.commits) {
                if let Some(commit) = commit {
                    self.open.take(shard, commit);
                }
            }
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.waiting.remove(&lease.node_id);
        for shard in shards {
            // ALLOC: one entry a shard told, at most MAX_TOLD past a reminder.
            state.told.insert(
                (shard.index_name.clone(), shard.shard),
                Told {
                    node: lease.node_id.clone(),
                    ephemeral: lease.ephemeral_id.clone(),
                    uuid: shard.index_uuid.clone(),
                },
            );
        }
    }
}

/// Sends the request over the transport client, signed as every forwarded
/// request is.
pub struct TransportHeldLink {
    client: Arc<Client>,
    auth: Arc<Authenticator>,
}

impl TransportHeldLink {
    /// A link calling through `client`, signing with `auth`.
    pub fn new(client: Arc<Client>, auth: Arc<Authenticator>) -> Self {
        Self { client, auth }
    }
}

impl HeldLink for TransportHeldLink {
    fn send(&self, lease: &NodeLease, request: &HeldRequest) -> Answer {
        let address: SocketAddr = lease.address.parse().map_err(|_| LinkError)?;
        // ALLOC: one request message, at most MAX_REQUEST_BYTES.
        let mut message = Vec::new();
        request
            .write(&mut Output::new(&mut message, MAX_REQUEST_BYTES))
            .map_err(|_| LinkError)?;
        let mac = self
            .auth
            .sign(
                HELD_ACTION,
                &message,
                &identity(&lease.node_id, &lease.ephemeral_id),
                &[],
            )
            .ok_or(LinkError)?;
        // ALLOC: the MAC header, one entry.
        let headers = [(MAC_HEADER.to_owned(), mac)];
        let peer = PeerId {
            address,
            // ALLOC: one ephemeral id a call.
            ephemeral_id: Some(lease.ephemeral_id.clone()),
        };
        let call = Call {
            action: HELD_ACTION,
            headers: &headers,
            compress: false,
            deadline: Instant::now().checked_add(SEND_TIMEOUT).ok_or(LinkError)?,
        };
        match self.client.call(&peer, call, |out| out.bytes(&message)) {
            Ok(answer) => HeldResponse::read(&mut Input::new(answer.message()))
                .map(Some)
                .map_err(|_| LinkError),
            Err(CallError::Remote(e)) if e.is_action_not_found() => Ok(None),
            Err(_) => Err(LinkError),
        }
    }
}

#[cfg(test)]
mod tests;
