//! A joined node tells its peers (`internal:serverless/lease/announce`), and
//! a peer that does not hold it reads the fleet's leases once.
//!
//! Without it a join goes unseen for up to the lease read period. The
//! announce is advisory: a peer that misses it reads at its next period, and
//! nothing that decides ownership consults the view it fills.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_cluster::lease::Membership;
use oss_transport::actions::lease::{
    ANNOUNCE_ACTION, AnnounceRequest, AnnounceResponse, LEAVE_ACTION,
};
use oss_transport::auth::{Authenticator, MAC_HEADER, identity};
use oss_transport::client::{Call, Client, PeerId};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

use crate::push_link::Leases;

mod leave;
mod send;

pub use leave::LeaveHandler;
use send::{rotation, send_rounds};

/// The most peers a joiner announces to: one cluster's most members, so every
/// peer hears it.
pub const MAX_ANNOUNCE: usize = 1024;

/// How many announces a joiner has in flight at once.
pub const ANNOUNCE_WORKERS: usize = 8;

/// How long one announce waits for its answer.
pub const SEND_TIMEOUT: Duration = Duration::from_millis(500);

/// The longest a leaving node spends telling its peers.
pub const LEAVE_LIMIT: Duration = Duration::from_secs(2);

/// The largest announce message.
const MAX_ANNOUNCE_BYTES: usize = 1024;

/// The fewest a node waits between two reads an announce asked for: a fleet
/// that starts together costs each node one read a gap.
pub const ANNOUNCE_GAP: Duration = Duration::from_secs(1);

/// What the handler needs of the node's view of the fleet.
pub trait Fleet: Send + Sync {
    /// Whether the view holds this incarnation of the node, live.
    fn holds(&self, node_id: &str, ephemeral_id: &str) -> bool;

    /// Reads the fleet's leases again; whether it could.
    fn read(&self) -> bool;
}

impl Fleet for Membership {
    fn holds(&self, node_id: &str, ephemeral_id: &str) -> bool {
        self.current()
            .iter()
            .any(|l| l.node_id == node_id && l.ephemeral_id == ephemeral_id && !l.revoked)
    }

    fn read(&self) -> bool {
        self.refresh().is_ok()
    }
}

/// When the node last read the fleet for a peer joining: an announce and a
/// membership provider share it, so together they read at most once a gap.
#[derive(Debug, Default)]
pub struct ReadClock {
    last: Mutex<Option<Instant>>,
    stamps: std::sync::atomic::AtomicU64,
}

impl ReadClock {
    /// Notes a read happening now.
    pub fn stamp(&self) {
        self.stamps
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }

    /// How many reads have been noted; a reader that sees it move knows
    /// someone else read.
    pub fn stamps(&self) -> u64 {
        self.stamps.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// How long ago the last read was, or `None` if there has been none.
    pub fn since(&self) -> Option<Duration> {
        let last = *self.last.lock().unwrap_or_else(PoisonError::into_inner);
        last.map(|at| at.elapsed())
    }
}

/// Whether a read is already waiting for the gap to pass.
struct Reads {
    waiting: bool,
}

/// Answers the announce on every node.
pub struct AnnounceHandler {
    fleet: Arc<dyn Fleet>,
    gap: Duration,
    clock: Arc<ReadClock>,
    reads: Arc<Mutex<Reads>>,
}

enum Due {
    /// Read now.
    Now,
    /// A read is queued for when the gap ends: it covers this announce.
    Later,
    /// A read is queued already.
    Queued,
}

impl AnnounceHandler {
    /// A handler reading through `fleet`, at most once a `gap`: an announce
    /// inside the gap queues one read for when it ends, however many come.
    pub fn new(fleet: Arc<dyn Fleet>, gap: Duration) -> Self {
        Self::sharing(fleet, gap, Arc::new(ReadClock::default()))
    }

    /// As [`new`](Self::new), the gap counted from reads `clock` records, so
    /// another reader of the fleet that stamps it shares the gap.
    pub fn sharing(fleet: Arc<dyn Fleet>, gap: Duration, clock: Arc<ReadClock>) -> Self {
        Self {
            fleet,
            gap,
            clock,
            reads: Arc::new(Mutex::new(Reads { waiting: false })),
        }
    }

    /// The action it answers.
    pub const ACTION: &'static str = ANNOUNCE_ACTION;

    fn due(&self) -> Due {
        let mut reads = self.reads.lock().unwrap_or_else(PoisonError::into_inner);
        let wait = self
            .clock
            .since()
            .map(|ago| self.gap.saturating_sub(ago))
            .filter(|wait| !wait.is_zero());
        let Some(wait) = wait else {
            self.clock.stamp();
            return Due::Now;
        };
        if reads.waiting {
            return Due::Queued;
        }
        reads.waiting = true;
        let fleet = Arc::clone(&self.fleet);
        let shared = Arc::clone(&self.reads);
        let clock = Arc::clone(&self.clock);
        let spawned = std::thread::Builder::new()
            .name("lease-announce-read".to_owned())
            .spawn(move || {
                std::thread::sleep(wait);
                fleet.read();
                let mut reads = shared.lock().unwrap_or_else(PoisonError::into_inner);
                clock.stamp();
                reads.waiting = false;
            });
        if spawned.is_err() {
            reads.waiting = false;
        }
        Due::Later
    }
}

impl Handler for AnnounceHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let announce = AnnounceRequest::read(&mut Input::new(request.message))
            .map_err(|_| RemoteException::status("malformed lease announce", "BAD_REQUEST"))?;
        let refreshed = !self.fleet.holds(&announce.node_id, &announce.ephemeral_id)
            && match self.due() {
                Due::Now => self.fleet.read(),
                Due::Later | Due::Queued => false,
            };
        AnnounceResponse { refreshed }
            .write(out)
            .map_err(|_| RemoteException::status("lease announce answer", "INTERNAL_SERVER_ERROR"))
    }
}

/// Sends the announce, signed as every transport call is.
pub struct Announcer<L> {
    client: Arc<Client>,
    auth: Arc<Authenticator>,
    leases: L,
    node_id: String,
    ephemeral_id: String,
}

impl<L: Leases> Announcer<L> {
    /// An announcer for the node `node_id` incarnation `ephemeral_id`,
    /// finding peers in `leases`.
    pub fn new(
        client: Arc<Client>,
        auth: Arc<Authenticator>,
        leases: L,
        node_id: &str,
        ephemeral_id: &str,
    ) -> Self {
        Self {
            client,
            auth,
            leases,
            // ALLOC: this node's two ids, once.
            node_id: node_id.to_owned(),
            ephemeral_id: ephemeral_id.to_owned(),
        }
    }

    /// Tells up to [`MAX_ANNOUNCE`] live peers, one after another; gives how
    /// many answered that they read the fleet because of it. A peer that did
    /// not answer at all (not up yet, a lost message, a slow call) is told
    /// again after each of `retries`, so one lost message does not leave the
    /// join to the read period.
    pub fn announce(&self, retries: &[Duration]) -> usize {
        let leases = self.leases.current();
        let mut peers: Vec<&oss_format::NodeLease> = leases
            .iter()
            .filter(|l| l.node_id != self.node_id && !l.revoked)
            .take(MAX_ANNOUNCE)
            .collect();
        let start = rotation(&self.node_id, peers.len());
        peers.rotate_left(start);
        send_rounds(
            peers,
            retries,
            ANNOUNCE_WORKERS,
            |l| self.tell(l, ANNOUNCE_ACTION),
            std::thread::sleep,
        )
    }

    /// Tells every live peer this node is leaving, so none places a shard on
    /// it from now on; once each, no retry: the node is about to stop, and a
    /// peer that misses it learns of the stop by the refused connect.
    pub fn leave(&self) -> usize {
        // A stopping node does not wait on peers that do not answer: past
        // this, the rest learn of the stop by the refused connect.
        let until = Instant::now().checked_add(LEAVE_LIMIT);
        let leases = self.leases.current();
        let peers: Vec<&oss_format::NodeLease> = leases
            .iter()
            .filter(|l| l.node_id != self.node_id && !l.revoked)
            .take(MAX_ANNOUNCE)
            .collect();
        send_rounds(
            peers,
            &[],
            ANNOUNCE_WORKERS,
            |l| {
                until
                    .is_none_or(|u| Instant::now() < u)
                    .then(|| self.tell(l, LEAVE_ACTION))
                    .flatten()
            },
            std::thread::sleep,
        )
    }

    fn tell(&self, lease: &oss_format::NodeLease, action: &'static str) -> Option<bool> {
        let address: SocketAddr = lease.address.parse().ok()?;
        // ALLOC: one announce message, at most MAX_ANNOUNCE_BYTES.
        let mut message = Vec::new();
        AnnounceRequest {
            // ALLOC: this node's two ids, a message.
            node_id: self.node_id.clone(),
            ephemeral_id: self.ephemeral_id.clone(),
        }
        .write(&mut Output::new(&mut message, MAX_ANNOUNCE_BYTES))
        .ok()?;
        let mac = self.auth.sign(
            action,
            &message,
            &identity(&lease.node_id, &lease.ephemeral_id),
            &[],
        )?;
        // ALLOC: the MAC header, one entry.
        let headers = [(MAC_HEADER.to_owned(), mac)];
        let peer = PeerId {
            address,
            // ALLOC: one ephemeral id a call.
            ephemeral_id: Some(lease.ephemeral_id.clone()),
        };
        let call = Call {
            action,
            headers: &headers,
            compress: false,
            deadline: Instant::now().checked_add(SEND_TIMEOUT)?,
        };
        let answer = self
            .client
            .call(&peer, call, |out| out.bytes(&message))
            .ok()?;
        AnnounceResponse::read(&mut Input::new(answer.message()))
            .ok()
            .map(|r| r.refreshed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_transport::frame::VariableHeader;
    use oss_transport::version::WireVersion;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fake {
        known: Vec<(String, String)>,
        reads: AtomicUsize,
        works: bool,
    }

    impl Fleet for Fake {
        fn holds(&self, node_id: &str, ephemeral_id: &str) -> bool {
            self.known
                .iter()
                .any(|(n, e)| n == node_id && e == ephemeral_id)
        }
        fn read(&self) -> bool {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.works
        }
    }

    fn fake(known: &[(&str, &str)], works: bool) -> Arc<Fake> {
        Arc::new(Fake {
            known: known
                .iter()
                .map(|(n, e)| ((*n).to_owned(), (*e).to_owned()))
                .collect(),
            reads: AtomicUsize::new(0),
            works,
        })
    }

    fn ask(handler: &AnnounceHandler, node: &str, ephemeral: &str) -> bool {
        let mut message = Vec::new();
        AnnounceRequest {
            node_id: node.to_owned(),
            ephemeral_id: ephemeral.to_owned(),
        }
        .write(&mut Output::new(&mut message, 64))
        .expect("write");
        answer(handler, &message).expect("answered")
    }

    fn answer(handler: &AnnounceHandler, message: &[u8]) -> Result<bool, RemoteException> {
        let variable = VariableHeader::default();
        let request = Request {
            action: AnnounceHandler::ACTION,
            variable: &variable,
            message,
            version: WireVersion::SHELL,
        };
        let mut sink = Vec::new();
        handler.handle(&request, &mut Output::new(&mut sink, 16))?;
        Ok(AnnounceResponse::read(&mut Input::new(&sink))
            .expect("read")
            .refreshed)
    }

    #[test]
    fn a_leave_leaves_that_process_out_of_placement_and_reads_nothing() {
        let departed = Arc::<crate::departed::Departed>::default();
        let handler = LeaveHandler(Arc::clone(&departed));
        let mut message = Vec::new();
        AnnounceRequest {
            node_id: "b".to_owned(),
            ephemeral_id: "e2".to_owned(),
        }
        .write(&mut Output::new(&mut message, 64))
        .expect("write");
        let signed = |sender: &str| {
            let mut variable = VariableHeader::default();
            variable.request_headers.push((
                oss_transport::auth::MAC_HEADER.to_owned(),
                format!("1:{sender}:1000:nonce:00"),
            ));
            variable
        };
        // A peer cannot say another process is leaving.
        let other = signed("c/e9");
        let forged = Request {
            action: LeaveHandler::ACTION,
            variable: &other,
            message: &message,
            version: WireVersion::SHELL,
        };
        assert!(
            handler
                .handle(&forged, &mut Output::new(&mut Vec::new(), 16))
                .is_err()
        );
        assert!(!departed.is("b", "e2"));
        let variable = signed("b/e2");
        let request = Request {
            action: LeaveHandler::ACTION,
            variable: &variable,
            message: &message,
            version: WireVersion::SHELL,
        };
        let mut sink = Vec::new();
        handler
            .handle(&request, &mut Output::new(&mut sink, 16))
            .expect("answered");
        assert!(departed.is("b", "e2"));
        assert!(!departed.is("b", "e3"), "a restart is another process");
        let mut bad = Vec::new();
        assert!(
            handler
                .handle(
                    &Request {
                        message: &[],
                        ..request
                    },
                    &mut Output::new(&mut bad, 16)
                )
                .is_err()
        );
    }

    #[test]
    fn an_unknown_joiner_makes_the_node_read_the_fleet_once() {
        let fleet = fake(&[("a", "e")], true);
        let handler = AnnounceHandler::new(fleet.clone(), Duration::ZERO);
        assert!(ask(&handler, "b", "e2"));
        assert_eq!(fleet.reads.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_read_another_reader_just_made_defers_the_announce_read_to_the_gap() {
        let fleet = fake(&[("a", "e")], true);
        let clock = Arc::new(ReadClock::default());
        let handler =
            AnnounceHandler::sharing(fleet.clone(), Duration::from_millis(200), clock.clone());
        clock.stamp();
        assert!(!ask(&handler, "b", "e2"), "queued, not read now");
        assert_eq!(
            fleet.reads.load(Ordering::SeqCst),
            0,
            "inside the shared gap"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while fleet.reads.load(Ordering::SeqCst) < 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            fleet.reads.load(Ordering::SeqCst),
            1,
            "one read when the gap ends"
        );
    }

    #[test]
    fn a_joiner_already_held_reads_nothing() {
        let fleet = fake(&[("b", "e2")], true);
        let handler = AnnounceHandler::new(fleet.clone(), Duration::ZERO);
        assert!(!ask(&handler, "b", "e2"));
        assert_eq!(fleet.reads.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_restarted_joiner_is_not_the_one_held() {
        let fleet = fake(&[("b", "old")], true);
        let handler = AnnounceHandler::new(fleet.clone(), Duration::ZERO);
        assert!(ask(&handler, "b", "new"));
        assert_eq!(fleet.reads.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn announces_inside_the_gap_cost_one_read_now_and_one_when_it_ends() {
        let fleet = fake(&[], true);
        let handler = AnnounceHandler::new(fleet.clone(), Duration::from_millis(150));
        assert!(ask(&handler, "b", "e"));
        for i in 0..20 {
            assert!(!ask(&handler, &format!("c{i}"), "e"));
        }
        assert_eq!(fleet.reads.load(Ordering::SeqCst), 1);
        let deadline = Instant::now() + Duration::from_secs(5);
        while fleet.reads.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        // Past the gap the queued read has run, once.
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(fleet.reads.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_read_that_failed_is_not_reported() {
        let fleet = fake(&[], false);
        let handler = AnnounceHandler::new(fleet, Duration::ZERO);
        assert!(!ask(&handler, "b", "e"));
    }

    #[test]
    fn a_malformed_announce_is_refused_without_a_read() {
        let fleet = fake(&[], true);
        let handler = AnnounceHandler::new(fleet.clone(), Duration::ZERO);
        assert!(answer(&handler, &[9, 1]).is_err());
        assert_eq!(fleet.reads.load(Ordering::SeqCst), 0);
    }
}
