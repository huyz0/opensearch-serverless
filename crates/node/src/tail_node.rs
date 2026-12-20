//! The tail overlay as an assembled node holds it: the writer side that
//! keeps and pushes acknowledged writes and answers fetches, the reader
//! side that fetches and holds them, and the transport handlers for both.
//!
//! Built only under `serverless.search.tail_overlay.enabled`; off, nothing
//! here exists and the write path and searches are as they were.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use oss_cluster::lease::LeaseClock;
use oss_format::WalRecord;
use oss_transport::actions::tail::{FETCH_ACTION, PUSH_ACTION};
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;

use crate::handlers::{Duplicate, Registry};
use crate::newest_ask::{LiveWriter, LiveWriters};
use crate::overlay_builder::TailFetcher;
use crate::push_link::Leases;
use crate::tail_keep::TailKeep;
use crate::tail_link::{TailFetchHandler, TransportTailLink};
use crate::tail_push::{TailLink, TailPush};
use crate::tail_reader_link::TransportTailFetch;
use crate::tail_serve::{ShardFacts, TailServe};
use crate::writer::{TailSink, WriterRole};

/// The nodes a node's leases show live: unexpired and not revoked.
pub struct LeaseWriters<L> {
    leases: L,
    clock: Arc<dyn LeaseClock>,
}

impl<L: Leases> LeaseWriters<L> {
    /// Writers found in `leases`, expiry judged by `clock`.
    pub fn new(leases: L, clock: Arc<dyn LeaseClock>) -> Self {
        Self { leases, clock }
    }
}

impl<L: Leases> LiveWriters for LeaseWriters<L> {
    fn live(&self, node_id: &str) -> Option<LiveWriter> {
        let now = self.clock.now_millis();
        let leases = self.leases.current();
        let lease = leases
            .iter()
            .find(|l| l.node_id == node_id && !l.revoked && l.expires_at_millis > now)?;
        Some(LiveWriter {
            address: lease.address.parse::<SocketAddr>().ok()?,
            // ALLOC: one id a lookup.
            ephemeral_id: lease.ephemeral_id.clone(),
            // ALLOC: the zone's name, one a lookup.
            zone: lease.zone().map(std::sync::Arc::from),
        })
    }
}

/// What the node supplies to turn the tail overlay on.
pub struct TailParts {
    /// `serverless.search.tail_overlay.enabled`.
    pub enabled: bool,
    /// This node's id, the name readers subscribe under.
    pub node_id: String,
    /// Signs and verifies the tail actions.
    pub auth: Arc<Authenticator>,
    /// Asks a shard's writer for the records past a commit.
    pub fetcher: Arc<dyn TailFetcher>,
    /// Sends a push to a reader.
    pub link: Arc<dyn TailLink>,
    /// Counts the milliseconds grants and holds are judged in.
    pub clock: Arc<dyn LeaseClock>,
    /// Whether this node's ownership of its shards is in doubt.
    pub in_doubt: Arc<dyn Fn() -> bool + Send + Sync>,
    /// How often queued pushes are flushed.
    pub flush_every: Duration,
    /// `serverless.search.refresh_visibility`: whether a refresh waits for
    /// search nodes, and whether a search answers only under a grant from
    /// the shard's writer (`everywhere`).
    pub visibility: crate::writer::RefreshVisibility,
    /// Reads whether a shard's head is released; see
    /// [`crate::tail_fresh::TailFresh::with_unowned`].
    pub unowned: Option<crate::tail_fresh::Unowned>,
    /// Reads which node a shard's head names; see
    /// [`crate::tail_fresh::TailFresh::with_owner`].
    pub owner: Option<crate::tail_fresh::Owner>,
}

impl TailParts {
    /// Parts calling through `client` and finding peers in `leases`.
    pub fn over_transport<L: Leases + Clone + 'static>(
        enabled: bool,
        node_id: &str,
        client: Arc<Client>,
        auth: Arc<Authenticator>,
        leases: L,
        clock: Arc<dyn LeaseClock>,
    ) -> Self {
        Self {
            enabled,
            // ALLOC: one id, once.
            node_id: node_id.to_owned(),
            fetcher: Arc::new(TransportTailFetch::new(
                Arc::clone(&client),
                Arc::clone(&auth),
                LeaseWriters::new(leases.clone(), Arc::clone(&clock)),
            )),
            link: Arc::new(TransportTailLink::new(client, Arc::clone(&auth), leases)),
            auth,
            clock,
            in_doubt: Arc::new(|| false),
            flush_every: Duration::from_millis(10),
            visibility: crate::writer::RefreshVisibility::Owner,
            unowned: None,
            owner: None,
        }
    }

    /// These parts reading whether a shard's head is released through
    /// `unowned`.
    #[must_use]
    pub fn with_unowned(mut self, unowned: crate::tail_fresh::Unowned) -> Self {
        self.unowned = Some(unowned);
        self
    }

    /// These parts reading which node a shard's head names through `owner`.
    #[must_use]
    pub fn with_owner(mut self, owner: crate::tail_fresh::Owner) -> Self {
        self.owner = Some(owner);
        self
    }

    /// These parts under `visibility`.
    #[must_use]
    pub fn with_visibility(mut self, visibility: crate::writer::RefreshVisibility) -> Self {
        self.visibility = visibility;
        self
    }
}

struct RoleFacts {
    role: Arc<WriterRole>,
    in_doubt: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl ShardFacts for RoleFacts {
    fn writes(&self, uuid: &str, shard: u32) -> bool {
        self.role.held(uuid, shard)
    }

    fn ownership_in_doubt(&self) -> bool {
        (self.in_doubt)()
    }

    fn overlay_on(&self, _: &str, _: u32) -> bool {
        // Only built with the setting on.
        true
    }

    fn max_seq_no(&self, uuid: &str, shard: u32) -> i64 {
        self.role.max_seq_no(uuid, shard)
    }

    fn hold_handed(&self, index: &str, uuid: &str, shard: u32) -> bool {
        self.role
            .index_info(index)
            .filter(|info| info.uuid == uuid)
            .is_some_and(|info| self.role.hold_handed(&info, shard))
    }
}

struct Sink {
    serve: Arc<TailServe>,
    keep: Arc<TailKeep>,
    push: Arc<TailPush>,
    /// Refreshes answered from the tail, and refreshes that fell back to a
    /// publish, whatever it then did.
    from_tail: AtomicU64,
    fell_back: AtomicU64,
    /// Pressed shards whose staged commit was written, and pressed shards
    /// published in full.
    pressure_flushes: AtomicU64,
    pressure_publishes: AtomicU64,
}

impl TailSink for Sink {
    fn acked(&self, index: &str, uuid: &str, shard: u32, records: &[WalRecord<'static>]) {
        self.push.acked(index, uuid, shard, records, true);
    }

    fn published(&self, uuid: &str, shard: u32, checkpoint: i64) {
        self.keep.published(uuid, shard, checkpoint);
    }

    fn released(&self, uuid: &str, shard: u32) {
        self.serve.released(uuid, shard);
    }

    fn await_visible(&self, uuid: &str, shard: u32, grants: bool) -> bool {
        // Pushes cannot make visible what the keep dropped for room: a reader
        // that opens a commit older than it is refused, so the refresh
        // publishes instead.
        self.push
            .await_search_nodes(uuid, shard, crate::tail_await::WAIT, grants)
            && !self.keep.unheld(uuid, shard)
    }

    fn refreshed(&self, from_tail: bool) {
        let counter = if from_tail {
            &self.from_tail
        } else {
            &self.fell_back
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    fn pressed(&self) -> Vec<crate::tail_keep::Pressed> {
        self.keep.pressed()
    }

    fn holds_through(&self, uuid: &str, shard: u32, through: i64) -> bool {
        self.keep.holds_through(uuid, shard, through)
    }

    fn relieved(&self, flushed: bool) {
        let counter = if flushed {
            &self.pressure_flushes
        } else {
            &self.pressure_publishes
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    fn stats_json(&self) -> Option<String> {
        let k = self.keep.stats();
        // ALLOC: one short JSON object, per stats call.
        Some(format!(
            "{{\"kept\":{{\"records\":{},\"bytes\":{},\"high_records\":{},\"high_bytes\":{}}},\"unheld_shards\":{},\"dropped\":{},\"refreshes\":{{\"from_tail\":{},\"fell_back\":{}}},\"pressure_flushes\":{},\"pressure_publishes\":{}}}",
            k.records,
            k.bytes,
            k.high_records,
            k.high_bytes,
            k.unheld_shards,
            k.dropped,
            self.from_tail.load(Ordering::Relaxed),
            self.fell_back.load(Ordering::Relaxed),
            self.pressure_flushes.load(Ordering::Relaxed),
            self.pressure_publishes.load(Ordering::Relaxed),
        ))
    }
}

/// Runs a flush every interval until dropped; dropping it stops the thread
/// at once, not at the next tick.
struct FlushTimer {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl FlushTimer {
    fn spawn(flush: impl Fn() + Send + 'static, every: Duration) -> Self {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let signal = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("tail-flush".to_owned())
            .spawn(move || {
                let (flag, wake) = &*signal;
                loop {
                    let stopped = flag.lock().unwrap_or_else(PoisonError::into_inner);
                    let (stopped, _) = wake
                        .wait_timeout_while(stopped, every, |stopped| !*stopped)
                        .unwrap_or_else(PoisonError::into_inner);
                    if *stopped {
                        return;
                    }
                    drop(stopped);
                    flush();
                }
            })
            .ok();
        Self { stop, thread }
    }
}

impl Drop for FlushTimer {
    fn drop(&mut self) {
        let (flag, wake) = &*self.stop;
        *flag.lock().unwrap_or_else(PoisonError::into_inner) = true;
        wake.notify_all();
        if let Some(thread) = self.thread.take() {
            // A flush that panicked already ended the thread.
            let _ = thread.join();
        }
    }
}

/// Changes the refresh visibility of a node that is running: the writer's
/// wait for search nodes and the reader's check for a grant, together.
#[derive(Clone)]
pub struct VisibilityHandle {
    role: Arc<WriterRole>,
    fresh: Arc<crate::tail_fresh::TailFresh>,
}

impl VisibilityHandle {
    /// Puts `visibility` in force on both sides.
    pub fn set(&self, visibility: crate::writer::RefreshVisibility) {
        self.role.set_refresh_visibility(visibility);
        self.fresh.set_mode(visibility.grants(), visibility.waits());
    }

    /// The writer's mode.
    pub fn writer_mode(&self) -> crate::writer::RefreshVisibility {
        self.role.refresh_visibility()
    }

    /// The reader's mode: grants, then applies.
    pub fn reader_mode(&self) -> (bool, bool) {
        self.fresh.mode()
    }
}

/// What a node holds while the tail overlay is on.
pub struct TailNode {
    /// Changes the visibility while the node runs.
    pub visibility: VisibilityHandle,
    /// The reader side: held records, the builder and its push handler.
    pub wired: crate::tail_overlay::Wired,
    /// The writer's keep.
    pub keep: Arc<TailKeep>,
    _timer: FlushTimer,
}

/// Why the tail overlay was not wired.
#[derive(Debug)]
pub enum TailError {
    /// A tail action already has a handler.
    Handler(Duplicate),
}

/// Wires both sides over `service` and `role` with `budget`'s
/// `open_indexes` pool. `None` when off or already wired.
///
/// # Errors
///
/// [`TailError::Handler`] when an action is registered twice.
pub fn wire<S: oss_blob::BlobStore + 'static>(
    service: &crate::search::SearchService<S>,
    role: &Arc<WriterRole>,
    budget: oss_mem::MemoryBudget,
    parts: TailParts,
) -> Result<Option<(TailNode, Registry)>, TailError> {
    if !parts.enabled {
        return Ok(None);
    }
    let clock = Arc::clone(&parts.clock);
    let reader_clock: crate::tail_reader_link::Clock = Arc::new(move || clock.now_millis());
    let Some(wired) = crate::tail_overlay::wire(
        service,
        true,
        budget,
        Arc::clone(&parts.fetcher),
        // ALLOC: one id, once.
        parts.node_id.clone(),
        Arc::clone(&reader_clock),
    ) else {
        return Ok(None);
    };
    let mut fresh = crate::tail_fresh::TailFresh::new(
        Arc::clone(&wired.held),
        parts.fetcher,
        parts.node_id,
        Arc::clone(&reader_clock),
        parts.visibility.grants(),
    )
    .applying(parts.visibility.waits());
    if let Some(unowned) = parts.unowned {
        fresh = fresh.with_unowned(unowned);
    }
    if let Some(owner) = parts.owner {
        fresh = fresh.with_owner(owner);
    }
    let fresh = Arc::new(fresh);
    service.set_tail_fresh(Arc::clone(&fresh));
    let keep = Arc::new(TailKeep::new());
    let facts: Arc<dyn ShardFacts> = Arc::new(RoleFacts {
        role: Arc::clone(role),
        in_doubt: parts.in_doubt,
    });
    let serve = Arc::new(TailServe::new(
        Arc::clone(&keep),
        Arc::clone(&facts),
        parts.clock,
    ));
    let push = Arc::new(TailPush::new(
        Arc::clone(&keep),
        Arc::clone(&serve),
        parts.link,
        facts,
    ));
    let mut registry = Registry::new(parts.auth);
    registry
        .add(FETCH_ACTION, TailFetchHandler::new(Arc::clone(&serve)))
        .map_err(TailError::Handler)?;
    registry
        .add(
            PUSH_ACTION,
            crate::tail_reader_link::TailPushHandler::new(
                Arc::clone(&wired.held),
                Arc::clone(&reader_clock),
            ),
        )
        .map_err(TailError::Handler)?;
    role.set_refresh_visibility(parts.visibility);
    role.set_tail_sink(Arc::new(Sink {
        serve,
        keep: Arc::clone(&keep),
        push: Arc::clone(&push),
        from_tail: AtomicU64::new(0),
        fell_back: AtomicU64::new(0),
        pressure_flushes: AtomicU64::new(0),
        pressure_publishes: AtomicU64::new(0),
    }));
    let timer = FlushTimer::spawn(move || push.flush(), parts.flush_every);
    let visibility = VisibilityHandle {
        role: Arc::clone(role),
        fresh,
    };
    Ok(Some((
        TailNode {
            visibility,
            wired,
            keep,
            _timer: timer,
        },
        registry,
    )))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Instant;

    use super::*;

    fn counting() -> (Arc<AtomicU32>, impl Fn() + Send + 'static) {
        let count = Arc::new(AtomicU32::new(0));
        let seen = Arc::clone(&count);
        (count, move || {
            seen.fetch_add(1, Ordering::SeqCst);
        })
    }

    #[test]
    fn a_timer_flushes_each_interval_and_never_after_it_is_dropped() {
        let (count, flush) = counting();
        let timer = FlushTimer::spawn(flush, Duration::from_millis(1));
        let deadline = Instant::now() + Duration::from_secs(10);
        while count.load(Ordering::SeqCst) < 3 {
            assert!(Instant::now() < deadline, "the timer flushes");
            std::thread::yield_now();
        }
        drop(timer);
        let after = count.load(Ordering::SeqCst);
        // Twenty intervals: a thread left running would flush in them.
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(count.load(Ordering::SeqCst), after, "the thread stopped");
    }

    #[test]
    fn dropping_a_timer_stops_it_before_its_interval_and_nothing_flushed_early() {
        let (count, flush) = counting();
        let timer = FlushTimer::spawn(flush, Duration::from_secs(3600));
        let (done, dropped) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            drop(timer);
            let _ = done.send(());
        });
        assert!(
            dropped.recv_timeout(Duration::from_secs(30)).is_ok(),
            "woken at once, not at the hour"
        );
        assert_eq!(
            count.load(Ordering::SeqCst),
            0,
            "no flush before the interval"
        );
    }
}
