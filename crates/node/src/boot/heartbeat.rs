//! A node answers a watcher's ping (`internal:serverless/lease/heartbeat`)
//! with the process it is and the fields that change faster than a lease
//! renews (spec `docs/specs/lease-heartbeat`).
//!
//! The answer is advisory like the fleet view: it decides who is silent, and
//! a verdict is written down by `Membership::revoke_missed` (or
//! `Membership::revoke_dead` under the anchor), never by this.

pub mod anchor;
pub mod decide;
pub mod ping;
pub(in crate::boot) mod wire;
pub mod zone_down;

pub(in crate::boot) use ping::start;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use oss_cluster::lease::Membership;
use oss_transport::actions::lease::{
    DEAD_ACTION, HEARTBEAT_ACTION, HeartbeatAck, HeartbeatRequest,
};
use oss_transport::actions::probe::{PROBE_ACTION, ProbeAnswer, ProbeRequest};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

/// Answers a watcher's ping for this node.
pub struct HeartbeatHandler(pub Arc<Membership>);

impl HeartbeatHandler {
    /// The action it answers.
    pub const ACTION: &'static str = HEARTBEAT_ACTION;
}

impl Handler for HeartbeatHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let ping = HeartbeatRequest::read(&mut Input::new(request.message))
            .map_err(|_| RemoteException::status("a heartbeat", "BAD_REQUEST"))?;
        let own = self
            .0
            .own()
            .ok_or_else(|| RemoteException::status("not enrolled", "SERVICE_UNAVAILABLE"))?;
        HeartbeatAck {
            same_process: own.ephemeral_id == ping.ephemeral_id,
            held: own.held,
            cap: own.cap,
            in_use: own.in_use,
            refused: own.refused,
            draining: false,
        }
        .write(out)
        .map_err(|_| RemoteException::status("a heartbeat answer", "INTERNAL_SERVER_ERROR"))
    }
}

/// Hears that a verdict declared a process dead (`internal:serverless/lease/dead`).
/// A notice naming this process stops it holding its lease good and asks
/// for a renewal at the next tick, so a node that is alive after all renews
/// at once. One naming another process asks for a fleet refresh at the next
/// tick, so the view drops the dead node within seconds, not at the next
/// period. A notice for an earlier process of this node does nothing. The
/// notice is advisory: it decides when to read the leases, never what they
/// say.
pub struct DeadHandler(
    pub Arc<Membership>,
    /// The client whose calls to the process named are failed at once.
    pub Option<Arc<oss_transport::client::Client>>,
);

impl DeadHandler {
    /// The action it answers.
    pub const ACTION: &'static str = DEAD_ACTION;
}

impl Handler for DeadHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let notice = HeartbeatRequest::read(&mut Input::new(request.message))
            .map_err(|_| RemoteException::status("a dead notice", "BAD_REQUEST"))?;
        let mine = self
            .0
            .own()
            .is_some_and(|own| own.ephemeral_id == notice.ephemeral_id);
        if mine {
            self.0.heard_revoked();
        } else {
            // Another process was judged dead: the view that lists it is
            // out of date, so it is read again at the next tick, and the
            // calls this node has waiting on it end now. The copy held of
            // it is dropped, so that read is not skipped: a dead writer
            // stays on the index for the reapers.
            self.0.forget_held_copy(&notice.ephemeral_id);
            self.0.request_refresh();
            if let Some(client) = &self.1
                && let Some(lease) = self
                    .0
                    .current()
                    .iter()
                    .find(|l| l.ephemeral_id == notice.ephemeral_id)
                && let Ok(address) = lease.address.parse()
            {
                client.close_peer(address, &lease.ephemeral_id);
            }
        }
        ProbeAnswer { answered: mine }
            .write(out)
            .map_err(|_| RemoteException::status("a dead answer", "INTERNAL_SERVER_ERROR"))
    }
}

/// Pings a node for a watcher that could not hear it and says whether it
/// answered (`internal:serverless/lease/probe`).
pub struct ProbeHandler {
    membership: Arc<Membership>,
    ping: Arc<dyn ping::Ping>,
    /// Probes being answered now: each holds a handler thread for up to a
    /// ping's timeout, so past [`MAX_PROBES_IN_FLIGHT`] the answer is refused.
    in_flight: AtomicUsize,
}

/// The most probes answered at once.
pub const MAX_PROBES_IN_FLIGHT: usize = 8;

/// Counts a probe in flight until dropped.
struct Flight<'a>(&'a AtomicUsize);

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl ProbeHandler {
    /// The action it answers.
    pub const ACTION: &'static str = PROBE_ACTION;

    /// A handler pinging through `ping` the nodes `membership` names.
    pub fn new(membership: Arc<Membership>, ping: Arc<dyn ping::Ping>) -> Self {
        Self {
            membership,
            ping,
            in_flight: AtomicUsize::new(0),
        }
    }
}

impl Handler for ProbeHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let probe = ProbeRequest::read(&mut Input::new(request.message))
            .map_err(|_| RemoteException::status("a probe", "BAD_REQUEST"))?;
        let _flight = Flight(&self.in_flight);
        if self.in_flight.fetch_add(1, Ordering::AcqRel) >= MAX_PROBES_IN_FLIGHT {
            return Err(RemoteException::status(
                "too many probes",
                "SERVICE_UNAVAILABLE",
            ));
        }
        let target = self
            .membership
            .current()
            .iter()
            .find(|l| {
                l.node_id == probe.target && l.ephemeral_id == probe.ephemeral_id && !l.revoked
            })
            .cloned() // ALLOC: one lease a probe.
            .ok_or_else(|| RemoteException::status("not a live node here", "NOT_FOUND"))?;
        let answered = self.ping.ping(&target).is_some_and(|ack| ack.same_process);
        ProbeAnswer { answered }
            .write(out)
            .map_err(|_| RemoteException::status("a probe answer", "INTERNAL_SERVER_ERROR"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_blob::{BlobStore, Emulator};
    use oss_cluster::lease::{LeaseConfig, SystemClock};
    use oss_format::NodeLease;
    use oss_transport::frame::VariableHeader;
    use oss_transport::stream::Input;
    use oss_transport::version::WireVersion;

    fn membership() -> Arc<Membership> {
        let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
        Arc::new(
            Membership::new(
                store,
                "d/",
                Arc::new(SystemClock),
                LeaseConfig {
                    ttl_millis: 60_000,
                    max_members: 8,
                    conditional_deletes: false,
                },
            )
            .expect("membership"),
        )
    }

    fn answer(handler: &HeartbeatHandler, ping: &HeartbeatRequest) -> Result<HeartbeatAck, ()> {
        let mut message = Vec::new();
        ping.write(&mut Output::new(&mut message, 256))
            .expect("write");
        let variable = VariableHeader::default();
        let request = Request {
            action: HeartbeatHandler::ACTION,
            variable: &variable,
            message: &message,
            version: WireVersion::SHELL,
        };
        let mut sink = Vec::new();
        handler
            .handle(&request, &mut Output::new(&mut sink, 1 << 10))
            .map_err(|_| ())?;
        Ok(HeartbeatAck::read(&mut Input::new(&sink)).expect("answer"))
    }

    #[test]
    fn a_node_answers_whether_it_is_the_process_pinged_and_refuses_before_it_is_enrolled() {
        let membership = membership();
        let handler = HeartbeatHandler(Arc::clone(&membership));
        let ping = |ephemeral: &str| HeartbeatRequest {
            from: "w".to_owned(),
            ephemeral_id: ephemeral.to_owned(),
        };
        assert!(answer(&handler, &ping("en1")).is_err(), "not enrolled");
        let mut lease = NodeLease::new("n1", "en1", "127.0.0.1:9300", 0);
        lease.held = 3;
        lease.cap = 100;
        lease.in_use = 7;
        lease.refused = 1;
        membership.renew(&lease).expect("renew");
        let same = answer(&handler, &ping("en1")).expect("answers");
        assert!(same.same_process);
        assert_eq!(
            (same.held, same.cap, same.in_use, same.refused),
            (3, 100, 7, 1)
        );
        assert!(!same.draining);
        assert!(
            !answer(&handler, &ping("an-earlier-process"))
                .expect("answers")
                .same_process,
            "a restarted node says it is not the process pinged"
        );
    }

    #[test]
    fn a_malformed_ping_is_refused() {
        let handler = HeartbeatHandler(membership());
        let variable = VariableHeader::default();
        let request = Request {
            action: HeartbeatHandler::ACTION,
            variable: &variable,
            message: &[9, b'a'],
            version: WireVersion::SHELL,
        };
        assert!(
            handler
                .handle(&request, &mut Output::new(&mut Vec::new(), 64))
                .is_err()
        );
    }

    #[test]
    fn a_dead_notice_for_this_process_asks_for_a_renewal_and_one_for_another_does_not() {
        let membership = membership();
        membership
            .renew(&NodeLease::new("n1", "en1", "127.0.0.1:9300", 0))
            .expect("renew");
        let handler = DeadHandler(Arc::clone(&membership), None);
        let tell = |ephemeral: &str| {
            let mut message = Vec::new();
            HeartbeatRequest {
                from: "w".to_owned(),
                ephemeral_id: ephemeral.to_owned(),
            }
            .write(&mut Output::new(&mut message, 256))
            .expect("write");
            let variable = VariableHeader::default();
            let request = Request {
                action: DeadHandler::ACTION,
                variable: &variable,
                message: &message,
                version: WireVersion::SHELL,
            };
            let mut sink = Vec::new();
            handler
                .handle(&request, &mut Output::new(&mut sink, 64))
                .expect("answers");
            ProbeAnswer::read(&mut Input::new(&sink))
                .expect("answer")
                .answered
        };
        assert!(!tell("an-earlier-process"));
        assert!(
            !membership.take_renewal_request(),
            "a notice for another process asks for no renewal"
        );
        assert!(
            membership.take_refresh_request(),
            "but for a read of the fleet"
        );
        assert!(!membership.take_refresh_request(), "once");
        assert!(tell("en1"));
        assert!(
            membership.take_renewal_request(),
            "the renewal is asked for"
        );
        assert!(
            !membership.take_refresh_request(),
            "a notice for this process asks for no refresh"
        );
    }

    #[test]
    fn a_malformed_dead_notice_is_refused_and_asks_for_nothing() {
        let membership = membership();
        membership
            .renew(&NodeLease::new("n1", "en1", "127.0.0.1:9300", 0))
            .expect("renew");
        let handler = DeadHandler(Arc::clone(&membership), None);
        let variable = VariableHeader::default();
        let request = Request {
            action: DeadHandler::ACTION,
            variable: &variable,
            message: &[9, b'a'],
            version: WireVersion::SHELL,
        };
        assert!(
            handler
                .handle(&request, &mut Output::new(&mut Vec::new(), 64))
                .is_err()
        );
        assert!(!membership.take_renewal_request());
    }

    struct Never;
    impl ping::Ping for Never {
        fn ping(&self, _: &oss_format::NodeLease) -> Option<HeartbeatAck> {
            None
        }
    }

    #[test]
    fn probes_past_the_limit_in_flight_are_refused_and_the_count_comes_back() {
        let handler = ProbeHandler::new(membership(), Arc::new(Never));
        let mut message = Vec::new();
        ProbeRequest {
            from: "w".to_owned(),
            target: "n1".to_owned(),
            ephemeral_id: "en1".to_owned(),
        }
        .write(&mut Output::new(&mut message, 256))
        .expect("write");
        let variable = VariableHeader::default();
        let request = Request {
            action: ProbeHandler::ACTION,
            variable: &variable,
            message: &message,
            version: WireVersion::SHELL,
        };
        let run = |handler: &ProbeHandler| {
            handler.handle(&request, &mut Output::new(&mut Vec::new(), 64))
        };
        handler
            .in_flight
            .store(MAX_PROBES_IN_FLIGHT, Ordering::SeqCst);
        assert!(run(&handler).is_err(), "full");
        assert_eq!(
            handler.in_flight.load(Ordering::SeqCst),
            MAX_PROBES_IN_FLIGHT,
            "a refused probe gives its slot back"
        );
        handler
            .in_flight
            .store(MAX_PROBES_IN_FLIGHT - 1, Ordering::SeqCst);
        // Room, but n1 is not a live node here: refused for that, slot returned.
        assert!(run(&handler).is_err());
        assert_eq!(
            handler.in_flight.load(Ordering::SeqCst),
            MAX_PROBES_IN_FLIGHT - 1
        );
    }
}
