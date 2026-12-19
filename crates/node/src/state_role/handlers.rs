//! The two actions' handlers ([ADR 0904] T2, T3): a replica message is
//! queued and acknowledged at once; a client call waits for the driver on
//! a lane of its own.
//!
//! [ADR 0904]: ../../../../docs/adr/0904-the-state-role-speaks-over-the-transport.md

use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::thread;
use std::time::Duration;

use oss_state::wire::{decode_request, encode_reply};
use oss_state::{NodeId, Reply};
use oss_transport::actions::state::{MAX_BODY_BYTES, StateFrame};
use oss_transport::auth::{MAC_HEADER, sender_of};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Defer, Handler, Later, MAX_DEFERRED, Request};
use oss_transport::stream::{Input, Output};

use super::groups::GroupSet;
use super::service::{Hand, Service};

/// The group's voters: a numeric id each, and the node id that speaks for
/// it on the transport.
#[derive(Clone, Debug)]
pub struct Members {
    /// The group.
    pub group: u64,
    /// `(voter id, node id)` at boot.
    pub voters: Vec<(NodeId, String)>,
    /// Members the group added since, written by the sender as it learns
    /// them; a replica removed later is still accepted (the group ignores
    /// it, and its farewell must arrive).
    pub learned: super::link::Learned,
}

impl Members {
    /// The voter a verified request's sender is, from the header the
    /// signing put there; `None` for anyone who is not a member.
    pub fn voter_of(&self, request: &Request<'_>) -> Option<NodeId> {
        let header = request.variable.header(MAC_HEADER)?;
        let node = sender_of(header)?.split('/').next()?;
        let found = self.voters.iter().find(|(_, n)| n == node);
        if let Some((id, _)) = found {
            return Some(*id);
        }
        self.learned
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|(_, n)| n == node)
            .map(|(id, _)| *id)
    }
}

/// The service a node runs, or nothing while it starts, restarts after a
/// disk failure, or is off.
#[derive(Default)]
pub struct ServiceSlot {
    service: RwLock<Option<Arc<Service>>>,
    learned: super::link::Learned,
}

impl ServiceSlot {
    /// The members the group added since boot, shared with the sender.
    #[must_use]
    pub fn learned(&self) -> super::link::Learned {
        Arc::clone(&self.learned)
    }

    /// Sets the running service.
    pub fn set(&self, service: Arc<Service>) {
        *self.service.write().unwrap_or_else(PoisonError::into_inner) = Some(service);
    }

    /// Takes the service away.
    pub fn clear(&self) -> Option<Arc<Service>> {
        self.service
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// The running service, if a live one is set.
    pub fn get(&self) -> Option<Arc<Service>> {
        self.service
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .filter(|s| !s.failed() && !s.removed())
    }
}

/// What any node may ask of the root: reads only.
fn open_to_any_node(call: &oss_state::wire::Request) -> bool {
    matches!(call, oss_state::wire::Request::Query(_))
}

/// Whether a write to the root's map is shaped like one: a map key and an
/// 8-byte group id, and the first range's key naming the first range.
fn map_write_ok(call: &oss_state::wire::Request, first: u64) -> bool {
    use oss_state::Op;
    match call {
        oss_state::wire::Request::Op(
            Op::Create { key, value, .. } | Op::Swap { key, value, .. },
        ) => {
            let id = <[u8; 8]>::try_from(&value[..]).map(u64::from_le_bytes);
            // The members the operator wants: a list, not a group id.
            if key == super::desired::DESIRED_KEY {
                return super::desired::parse(value).is_some();
            }
            // The pool of nodes that may hold data groups.
            if key == super::pool::POOL_KEY {
                return super::pool::parse(value).is_some();
            }
            key.starts_with("ranges/")
                && id.is_ok_and(|id| id != oss_state::ranges::ROOT)
                && (key != "ranges/" || id.is_ok_and(|v| v == first))
        }
        // The first range's key is never deleted.
        oss_state::wire::Request::Op(Op::Delete { key, .. }) => {
            key.starts_with("ranges/") && key != "ranges/"
        }
        // A range operation is for a data group, never the root.
        oss_state::wire::Request::Op(Op::Range(_)) => false,
        _ => true,
    }
}

// Threads that write held watches' answers.
const ANSWER_THREADS: usize = 4;

fn bad(why: &str) -> RemoteException {
    RemoteException::status(why, "BAD_REQUEST")
}

/// Starts a group this node was never told of, when a member of the node's
/// own configuration sends it a message for it.
pub trait Joiner: Send + Sync {
    /// A message for `group` came from the node `from`, which this node
    /// does not hold. Must not block.
    fn join(&self, group: u64, from: &str);
}

/// The node a verified request came from.
fn sender_node<'a>(request: &'a Request<'_>) -> Option<&'a str> {
    let header = request.variable.header(MAC_HEADER)?;
    sender_of(header)?.split('/').next()
}

/// The node and process a verified request came from.
fn sender_process<'a>(request: &'a Request<'_>) -> Option<(&'a str, &'a str)> {
    let header = request.variable.header(MAC_HEADER)?;
    sender_of(header)?.split_once('/')
}

/// Answers `internal:serverless/state/replica`.
pub struct ReplicaHandler {
    groups: Arc<GroupSet>,
}

impl ReplicaHandler {
    /// Handles messages for one group's service once it is set.
    pub fn new(members: Members, service: Arc<ServiceSlot>) -> Self {
        Self::over(GroupSet::single(members.group, Some(members), service))
    }

    /// Handles messages for every group in `groups`.
    pub fn over(groups: Arc<GroupSet>) -> Self {
        Self { groups }
    }
}

impl Handler for ReplicaHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let frame = StateFrame::read(&mut Input::new(request.message))
            .map_err(|_| bad("malformed state frame"))?;
        let Some(entry) = self.groups.get(frame.group) else {
            if let (Some(joiner), Some(from)) = (self.groups.joiner(), sender_node(request)) {
                joiner.join(frame.group, from);
                return Err(RemoteException::rejected("the group is starting"));
            }
            return Err(bad("not this node's group"));
        };
        let members = entry
            .members
            .ok_or_else(|| bad("the group has no member list"))?;
        let from = members
            .voter_of(request)
            .ok_or_else(|| RemoteException::security("not a member of the group", "FORBIDDEN"))?;
        if let Some(gate) = self.groups.gate()
            && !sender_process(request).is_some_and(|(node, process)| gate.admits(node, process))
        {
            return Err(RemoteException::rejected(
                "the sender is not the process confirmed at its address",
            ));
        }
        let msgs = super::link::batch::messages(&frame.body)
            .ok_or_else(|| bad("malformed replica message"))?;
        let service = entry
            .slot
            .get()
            .ok_or_else(|| RemoteException::rejected("the state role is starting"))?;
        // A full queue drops a message, as the network may.
        for msg in msgs {
            service.recv(from, msg);
        }
        StateFrame::ack(out).map_err(|_| bad("answer"))
    }
}

/// Answers `internal:serverless/state/call`. A watch that may be held is
/// answered later, so it holds no worker while it waits.
pub struct CallHandler {
    groups: Arc<GroupSet>,
    wait: Duration,
    // Held watches' answers, written by a thread of their own so the group's
    // driver never waits on a socket.
    // `None` when no answer thread started: watches are then not held.
    answers: Option<Mutex<SyncSender<(Later, u64, Reply)>>>,
}

impl CallHandler {
    /// Runs calls on the group's service once it is set, each waiting at
    /// most `wait` for the driver. `wait` must not exceed the clients'
    /// per-attempt timeout, or a worker stays parked after its caller left.
    pub fn new(group: u64, wait: Duration, service: Arc<ServiceSlot>) -> Self {
        Self::over(GroupSet::single(group, None, service), wait)
    }

    /// Runs calls on every group in `groups`. A range operation is taken
    /// only from a member of the group it is for.
    pub fn over(groups: Arc<GroupSet>, wait: Duration) -> Self {
        // ALLOC: room for as many answers as the transport defers by default.
        let (tx, rx) = mpsc::sync_channel::<(Later, u64, Reply)>(MAX_DEFERRED);
        let rx = Arc::new(Mutex::new(rx));
        // A few threads, so one caller that stops reading holds back only
        // the answers its thread is writing. They end when the handler, and
        // every held watch's sender, is gone.
        let mut started = 0_usize;
        for _ in 0..ANSWER_THREADS {
            let rx = Arc::clone(&rx);
            let spawned = thread::Builder::new()
                .name("state-watch-answers".to_owned())
                .spawn(move || {
                    loop {
                        let next = rx.lock().unwrap_or_else(PoisonError::into_inner).recv();
                        let Ok((later, group, reply)) = next else {
                            return;
                        };
                        match frame_bytes(group, &reply) {
                            Ok(bytes) => later.answer(&bytes),
                            Err(e) => later.fail(e),
                        }
                    }
                });
            started = started.saturating_add(usize::from(spawned.is_ok()));
        }
        if started == 0 {
            oss_obs::warn!("state watch answer threads failed to start; watches are not held");
        }
        Self {
            groups,
            wait,
            answers: (started > 0).then(|| Mutex::new(tx)),
        }
    }

    // A verified call: its group, the request and the service to run it on.
    fn checked(
        &self,
        request: &Request<'_>,
    ) -> Result<(u64, oss_state::wire::Request, Arc<Service>), RemoteException> {
        let frame = StateFrame::read(&mut Input::new(request.message))
            .map_err(|_| bad("malformed state frame"))?;
        let entry = self
            .groups
            .get(frame.group)
            .ok_or_else(|| bad("not this node's group"))?;
        let call = decode_request(&frame.body).ok_or_else(|| bad("malformed state request"))?;
        if matches!(
            call,
            oss_state::wire::Request::Op(oss_state::Op::Range(_) | oss_state::Op::Member(_))
        ) && !entry
            .members
            .as_ref()
            .is_some_and(|m| m.voter_of(request).is_some())
        {
            return Err(RemoteException::security(
                "a range or member operation is for the group's own members",
                "FORBIDDEN",
            ));
        }
        // Any node reads the root; its map is the members' to change.
        if frame.group == super::BOOT_GROUP
            && !open_to_any_node(&call)
            && entry
                .members
                .as_ref()
                .is_none_or(|m| m.voter_of(request).is_none())
        {
            return Err(RemoteException::security(
                "the range map is for the group's own members",
                "FORBIDDEN",
            ));
        }
        // The root holds the range map and nothing else.
        if frame.group == super::BOOT_GROUP && !map_write_ok(&call, self.groups.first_range()) {
            return Err(bad("the root group holds only the range map"));
        }
        let service = entry
            .slot
            .get()
            .ok_or_else(|| RemoteException::rejected("the state role is starting"))?;
        let (ids, place) = unreached_of(request);
        service.unreached(&ids, place);
        Ok((frame.group, call, service))
    }
}

// The members a caller says, in its signed headers, it could not reach
// before this call (at most a group's, anything unreadable left out), and
// how many others it told first (none if unreadable).
fn unreached_of(request: &Request<'_>) -> (Vec<NodeId>, u32) {
    let place = request
        .variable
        .header(super::link::PLACE_HEADER)
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);
    (
        parse_unreached(request.variable.header(super::link::UNREACHED_HEADER)),
        place,
    )
}

fn parse_unreached(header: Option<&str>) -> Vec<NodeId> {
    header
        .map(|ids| {
            // ALLOC: at most MOST_UNREACHED ids.
            ids.split(',')
                .filter_map(|id| id.parse().ok())
                .take(super::service::unreached::MOST_UNREACHED)
                .collect()
        })
        .unwrap_or_default()
}

// The bytes of `reply` as the answer to a call for `group`. After the driver
// has answered, a failure is not a refusal: it is not a 400, so a client
// never replays the write.
fn write_reply(group: u64, reply: &Reply, out: &mut Output<'_>) -> Result<(), RemoteException> {
    // ALLOC: one reply body, at most a page of keys.
    let mut body = Vec::new();
    encode_reply(reply, &mut body);
    StateFrame {
        group,
        body,
        ..StateFrame::default()
    }
    .write(out)
    .map_err(|_| RemoteException::status("answer too large", "INTERNAL_SERVER_ERROR"))
}

// The answer's bytes, for a call answered later.
fn frame_bytes(group: u64, reply: &Reply) -> Result<Vec<u8>, RemoteException> {
    // ALLOC: one framed reply body, at most a page of keys.
    let mut bytes = Vec::new();
    write_reply(
        group,
        reply,
        &mut Output::new(&mut bytes, MAX_BODY_BYTES.saturating_add(64)),
    )?;
    Ok(bytes)
}

// How long a watch may be held, when it is one.
fn hold_of(call: &oss_state::wire::Request) -> Option<Duration> {
    match call {
        oss_state::wire::Request::Query(oss_state::Query::Watch {
            after: Some(_),
            hold_ms,
            ..
        }) if *hold_ms > 0 => Some(Duration::from_millis(
            (*hold_ms).min(oss_state::MAX_WATCH_HOLD_MS),
        )),
        _ => None,
    }
}

impl Handler for CallHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let (group, call, service) = self.checked(request)?;
        self.answer_now(group, call, &service, out)
    }

    fn handle_or_defer(
        &self,
        request: &Request<'_>,
        out: &mut Output<'_>,
        mut defer: Defer<'_>,
    ) -> Result<(), RemoteException> {
        let (group, call, service) = self.checked(request)?;
        let (Some(hold), Some(answers)) = (hold_of(&call), self.answers.as_ref()) else {
            return self.answer_now(group, call, &service, out);
        };
        // Past the transport's bound the watch is answered at once.
        let Some(later) = defer.take() else {
            return self.answer_now(group, call, &service, out);
        };
        let tx = answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let hand: Hand = Box::new(move |reply| {
            // A full or closed channel drops the answer, which tells the
            // caller; never a wait on the driver's thread.
            let _ = tx.try_send((later, group, reply));
        });
        service.call_later(call, self.wait.saturating_add(hold), hand);
        Ok(())
    }
}

impl CallHandler {
    // Runs `call` on a worker that waits for it; a watch is not held, so
    // the worker waits no longer than for any read.
    fn answer_now(
        &self,
        group: u64,
        mut call: oss_state::wire::Request,
        service: &Service,
        out: &mut Output<'_>,
    ) -> Result<(), RemoteException> {
        if let oss_state::wire::Request::Query(oss_state::Query::Watch { hold_ms, .. }) = &mut call
        {
            *hold_ms = 0;
        }
        let reply = service.call(call, self.wait);
        write_reply(group, &reply, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_state::Op;
    use oss_state::wire::Request;

    #[test]
    fn the_wanted_members_register_takes_a_valid_list_and_is_never_deleted() {
        let write = |value: &[u8]| {
            Request::Op(Op::Create {
                key: super::super::DESIRED_KEY.to_owned(),
                value: value.to_vec(),
                rand: 1,
            })
        };
        assert!(map_write_ok(&write(b"1=a,2=b"), 2));
        assert!(!map_write_ok(&write(b"junk"), 2));
        assert!(!map_write_ok(&write(&2_u64.to_le_bytes()), 2));
        let delete = Request::Op(Op::Delete {
            key: super::super::DESIRED_KEY.to_owned(),
            expected: 1,
        });
        assert!(!map_write_ok(&delete, 2));
    }

    #[test]
    fn the_pool_register_takes_a_valid_pool_and_is_never_deleted() {
        let write = |value: &[u8]| {
            Request::Op(Op::Create {
                key: super::super::pool::POOL_KEY.to_owned(),
                value: value.to_vec(),
                rand: 1,
            })
        };
        assert!(map_write_ok(&write(b"replicas=1,4=a"), 2));
        assert!(!map_write_ok(&write(b"replicas=3,4=a"), 2));
        assert!(!map_write_ok(&write(&2_u64.to_le_bytes()), 2));
        let delete = Request::Op(Op::Delete {
            key: super::super::pool::POOL_KEY.to_owned(),
            expected: 1,
        });
        assert!(!map_write_ok(&delete, 2));
    }

    #[test]
    fn the_unreached_header_is_read_bounded_and_garbage_is_left_out() {
        assert!(parse_unreached(None).is_empty());
        assert_eq!(parse_unreached(Some("3")), vec![3]);
        assert_eq!(parse_unreached(Some("1,x,,2,-4")), vec![1, 2]);
        let many: Vec<String> = (0..100).map(|i: u64| i.to_string()).collect();
        assert_eq!(
            parse_unreached(Some(&many.join(","))).len(),
            super::super::service::unreached::MOST_UNREACHED
        );
    }
}
