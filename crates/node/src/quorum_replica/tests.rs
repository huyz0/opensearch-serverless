//! Tests of the replica's actions in process (`#[cfg(test)]`): `Off` and
//! `Starting`, answers equal to the replica's own, a read refused busy when
//! its answer cannot be reserved, the opener's outcomes, and stats.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_quorum_log::{FsDisk, OpenError, QuorumReplica, ReadRange, Run};
use oss_testkit::TempDir;
use oss_transport::actions::quorum_log::{
    APPEND_ACTION, INCARNATION_ACTION, IncarnationRequest, IncarnationResponse, LogFailure,
    LogReadEnd, LogReadRequest, LogReadResponse, READ_ACTION, RECOVER_ACTION, RunRequest,
    RunResponse, SEAL_ACTION, SealRequest, SealResponse,
};
use oss_transport::error::WireError;
use oss_transport::exception::RemoteException;
use oss_transport::frame::VariableHeader;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output, TaskId};
use oss_transport::version::WireVersion;

use super::{OpenRetry, ReplicaHandler, ReplicaSlot, State, start_open};

fn budget(transport: usize) -> MemoryBudget {
    MemoryBudget::new(
        &BudgetConfig::new(256 << 20)
            .with_pool(Pool::Transport, transport)
            .expect("fits"),
    )
}

/// Calls `handler` as the transport server would; the answer's bytes.
fn call(
    handler: &ReplicaHandler,
    action: &str,
    write: impl FnOnce(&mut Output<'_>) -> Result<(), WireError>,
) -> Result<Vec<u8>, RemoteException> {
    let mut message = Vec::new();
    write(&mut Output::new(&mut message, 64 << 20)).unwrap();
    let variable = VariableHeader::default();
    let request = Request {
        action,
        variable: &variable,
        message: &message,
        version: WireVersion::SHELL,
    };
    let mut reply = Vec::new();
    handler.handle(&request, &mut Output::new(&mut reply, 128 << 20))?;
    Ok(reply)
}

fn run_request<'a>(epoch: u64, first: u64, id: [u8; 16], frames: Vec<&'a [u8]>) -> RunRequest<'a> {
    RunRequest {
        parent: TaskId::EMPTY,
        writer: "w".to_owned(),
        epoch,
        incarnation: id,
        start: 0,
        first,
        lac: first.checked_sub(1),
        trim: 0,
        frames,
    }
}

fn seal(handler: &ReplicaHandler, epoch: u64) -> SealResponse {
    let ask = SealRequest {
        parent: TaskId::EMPTY,
        writer: "w".to_owned(),
        epoch,
    };
    let reply = call(handler, SEAL_ACTION, |o| ask.write(o)).unwrap();
    SealResponse::read(&mut Input::new(&reply)).unwrap()
}

fn append(handler: &ReplicaHandler, action: &str, ask: &RunRequest<'_>) -> RunResponse {
    let reply = call(handler, action, |o| ask.write(o)).unwrap();
    RunResponse::read(&mut Input::new(&reply)).unwrap()
}

fn read_ask(epoch: u64, id: Option<[u8; 16]>) -> LogReadRequest {
    LogReadRequest {
        parent: TaskId::EMPTY,
        writer: "w".to_owned(),
        epoch,
        incarnation: id,
        from: 0,
        to: 10,
        max_bytes: 1 << 20,
        headers: false,
    }
}

#[test]
fn without_a_replica_every_action_answers_off_or_starting() {
    for (slot, expect) in [
        (ReplicaSlot::off(), LogFailure::Off),
        (ReplicaSlot::opening(), LogFailure::Starting),
        (ReplicaSlot::with(State::Unprovable), LogFailure::Off),
    ] {
        let h = ReplicaHandler::new(Arc::clone(&slot), budget(1 << 20));
        let reply = call(&h, INCARNATION_ACTION, |o| {
            IncarnationRequest::default().write(o)
        })
        .unwrap();
        assert_eq!(
            IncarnationResponse::read(&mut Input::new(&reply)).unwrap(),
            IncarnationResponse(Err(expect.clone()))
        );
        for action in [APPEND_ACTION, RECOVER_ACTION] {
            let answer = append(&h, action, &run_request(1, 0, [0; 16], vec![b"x"]));
            assert_eq!(answer.failure, Some(expect.clone()));
        }
        assert_eq!(seal(&h, 1), SealResponse(Err(expect.clone())));
        let reply = call(&h, READ_ACTION, |o| read_ask(1, None).write(o)).unwrap();
        assert_eq!(
            LogReadResponse::read(&mut Input::new(&reply)).unwrap(),
            LogReadResponse(Err(expect.clone()))
        );
    }
    assert_eq!(ReplicaSlot::off().stats_json(), None);
    let starting = ReplicaSlot::opening().stats_json().unwrap();
    assert!(starting.contains("\"state\":\"starting\""), "{starting}");
    let unknown = ReplicaHandler::new(ReplicaSlot::off(), budget(1 << 20));
    assert!(call(&unknown, "internal:serverless/log/other", |_| Ok(())).is_err());
    assert!(call(&unknown, SEAL_ACTION, |o| o.byte(7)).is_err());
}

fn open_in(dir: &TempDir, name: &str) -> QuorumReplica {
    QuorumReplica::open(Box::new(FsDisk::new(dir.path().join(name)).unwrap())).unwrap()
}

#[test]
fn an_open_replica_answers_as_the_replica_does() {
    let dir = TempDir::new("quorum-handler");
    let twin = open_in(&dir, "twin");
    let slot = ReplicaSlot::with(State::Open(Arc::new(open_in(&dir, "served"))));
    let h = ReplicaHandler::new(Arc::clone(&slot), budget(256 << 20));
    let reply = call(&h, INCARNATION_ACTION, |o| {
        IncarnationRequest::default().write(o)
    })
    .unwrap();
    let IncarnationResponse(Ok(id)) = IncarnationResponse::read(&mut Input::new(&reply)).unwrap()
    else {
        panic!("no incarnation");
    };
    assert_ne!(id, twin.incarnation());
    let frames: [&[u8]; 4] = [b"zero", b"one", b"two", b"three"];
    // Each run as the twin answers it, by hand, and as the handler does.
    let both = |action: &str, ask: RunRequest<'_>| {
        let mut twin_ask = ask.clone();
        twin_ask.incarnation = twin.incarnation();
        let run = Run {
            writer: "w",
            epoch: twin_ask.epoch,
            incarnation: twin_ask.incarnation,
            start: twin_ask.start,
            first: twin_ask.first,
            lac: twin_ask.lac,
            trim: twin_ask.trim,
            frames: &twin_ask.frames,
        };
        let direct = if action == RECOVER_ACTION {
            twin.recover_run(&run)
        } else {
            twin.append_run(&run)
        };
        let served = append(&h, action, &ask);
        assert_eq!(served.through, direct.through, "{action} {ask:?}");
        assert_eq!(
            served.failure,
            direct.refusal.map(super::handler::failure),
            "{action} {ask:?}"
        );
        served
    };
    let first = both(APPEND_ACTION, run_request(1, 0, id, frames[..3].to_vec()));
    assert_eq!(first.through, Some(2));
    // A run stopped partway by a mismatch keeps its accepted prefix.
    let stopped = both(
        APPEND_ACTION,
        run_request(1, 1, id, vec![b"one", b"TWO", b"three"]),
    );
    assert_eq!(stopped.through, Some(1));
    assert_eq!(stopped.failure, Some(LogFailure::Mismatch));
    let next = both(APPEND_ACTION, run_request(1, 3, id, vec![frames[3]]));
    assert_eq!((next.through, next.failure), (Some(3), None));
    // A wrong incarnation is refused.
    let wiped = append(
        &h,
        APPEND_ACTION,
        &run_request(1, 4, [9; 16], vec![b"four"]),
    );
    assert_eq!(wiped.failure, Some(LogFailure::WrongIncarnation));
    // Seal answers with start and trim, as the replica does.
    let sealed = seal(&h, 1);
    let direct = twin.seal("w", 1).unwrap();
    let SealResponse(Ok(s)) = sealed else {
        panic!("{sealed:?}")
    };
    assert_eq!(
        (s.last, s.lac, s.start, s.trim),
        (direct.last, direct.lac, direct.start, direct.trim)
    );
    assert_eq!(s.incarnation, id);
    // A zombie append after the seal is fenced; a recover fills the epoch.
    let zombie = both(APPEND_ACTION, run_request(1, 4, id, vec![b"four"]));
    assert!(matches!(zombie.failure, Some(LogFailure::Fenced { .. })));
    let recovered = both(
        RECOVER_ACTION,
        run_request(1, 4, id, vec![b"four", b"five"]),
    );
    assert_eq!(recovered.through, Some(5));
    // A read answers the same entries as the replica.
    let reply = call(&h, READ_ACTION, |o| read_ask(1, Some(id)).write(o)).unwrap();
    let served = LogReadResponse::read(&mut Input::new(&reply)).unwrap();
    let mut buf = Vec::new();
    let range = ReadRange {
        writer: "w",
        epoch: 1,
        from: 0,
        to: 10,
        max_bytes: 1 << 20,
        headers: false,
    };
    let direct = twin.read(&range, &mut buf).unwrap();
    let LogReadResponse(Ok(read)) = served else {
        panic!("{served:?}")
    };
    let mine: Vec<(u64, &[u8])> = direct
        .entries
        .iter()
        .map(|(o, at)| (*o, &buf[at.clone()]))
        .collect();
    assert_eq!(read.entries, mine);
    assert_eq!(read.entries.len(), 6);
    assert_eq!(read.end, LogReadEnd::Lacks(6));
    assert_eq!(read.incarnation, id);
    // A read naming another incarnation is refused.
    let reply = call(&h, READ_ACTION, |o| read_ask(1, Some([9; 16])).write(o)).unwrap();
    assert_eq!(
        LogReadResponse::read(&mut Input::new(&reply)).unwrap(),
        LogReadResponse(Err(LogFailure::WrongIncarnation))
    );
    // Stats count each answer by outcome.
    let stats = slot.stats_json().unwrap();
    for part in [
        "\"state\":\"open\"",
        "\"append\":{\"ok\":2,\"fenced\":1,\"wrong_incarnation\":1,\"mismatch\":1}",
        "\"recover\":{\"ok\":1}",
        "\"read\":{\"ok\":1,\"wrong_incarnation\":1}",
        "\"seal\":{\"ok\":1}",
        "\"writers\":1",
    ] {
        assert!(stats.contains(part), "{part} in {stats}");
    }
}

#[test]
fn a_headers_read_answers_each_entrys_prefix_and_header_only() {
    let dir = TempDir::new("quorum-headers");
    let slot = ReplicaSlot::with(State::Open(Arc::new(open_in(&dir, "served"))));
    let h = ReplicaHandler::new(slot, budget(256 << 20));
    let reply = call(&h, INCARNATION_ACTION, |o| {
        IncarnationRequest::default().write(o)
    })
    .unwrap();
    let IncarnationResponse(Ok(id)) = IncarnationResponse::read(&mut Input::new(&reply)).unwrap()
    else {
        panic!("no incarnation");
    };
    // The node log's prefix (magic, version, header length 3), a
    // 3-byte header, then a body.
    let entry: &[u8] = b"\xAB\xCD\xEF\x01\x03\x00\x00\x00\x03hdrBODY-BYTES";
    let appended = append(
        &h,
        APPEND_ACTION,
        &run_request(1, 0, id, vec![entry, entry]),
    );
    assert_eq!(appended.through, Some(1));
    assert!(matches!(seal(&h, 1), SealResponse(Ok(_))));
    let ask = LogReadRequest {
        headers: true,
        ..read_ask(1, Some(id))
    };
    let reply = call(&h, READ_ACTION, |o| ask.write(o)).unwrap();
    let LogReadResponse(Ok(read)) = LogReadResponse::read(&mut Input::new(&reply)).unwrap() else {
        panic!("a headers read refused")
    };
    assert_eq!(read.entries, vec![(0, &entry[..12]), (1, &entry[..12])]);
}

#[test]
fn a_read_whose_answer_cannot_be_reserved_is_refused_busy() {
    let dir = TempDir::new("quorum-busy");
    let replica = open_in(&dir, "r");
    replica.seal("w", 1).unwrap();
    let slot = ReplicaSlot::with(State::Open(Arc::new(replica)));
    let h = ReplicaHandler::new(slot, budget(1 << 20));
    let refused = call(&h, READ_ACTION, |o| read_ask(1, None).write(o)).unwrap_err();
    assert_eq!(refused.http_status(), 429);
}

#[test]
fn a_headers_read_also_reserves_its_scratch_entry() {
    let dir = TempDir::new("quorum-busy-headers");
    let replica = open_in(&dir, "r");
    replica.seal("w", 1).unwrap();
    let slot = ReplicaSlot::with(State::Open(Arc::new(replica)));
    // Room for a whole read's answer, not for it and a frame of scratch.
    let h = ReplicaHandler::new(slot, budget(24 << 20));
    assert!(call(&h, READ_ACTION, |o| read_ask(1, None).write(o)).is_ok());
    let ask = LogReadRequest {
        headers: true,
        ..read_ask(1, None)
    };
    let refused = call(&h, READ_ACTION, |o| ask.write(o)).unwrap_err();
    assert_eq!(refused.http_status(), 429);
}

fn retry() -> OpenRetry {
    OpenRetry {
        first: Duration::from_millis(5),
        max: Duration::from_millis(20),
        ..OpenRetry::default()
    }
}

fn wait_for(what: impl Fn() -> bool) -> bool {
    let until = Instant::now().checked_add(Duration::from_secs(10)).unwrap();
    let until = Some(until);
    while until.is_some_and(|u| Instant::now() < u) {
        if what() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

#[test]
fn the_opener_retries_a_held_journal_and_turns_off_an_unprovable_one() {
    let dir = TempDir::new("quorum-open");
    let path = dir.path().join("r");
    let tries = Arc::new(AtomicU32::new(0));
    let slot = ReplicaSlot::opening();
    let counted = Arc::clone(&tries);
    let opened = start_open(
        Arc::clone(&slot),
        Box::new(move || {
            if counted.fetch_add(1, Ordering::SeqCst) < 2 {
                return Err(OpenError::Locked);
            }
            QuorumReplica::open(Box::new(FsDisk::new(&path).unwrap()))
        }),
        retry(),
    )
    .unwrap();
    opened.join().unwrap();
    assert_eq!(tries.load(Ordering::SeqCst), 3);
    assert!(slot.replica().is_some());

    let slot = ReplicaSlot::opening();
    start_open(
        Arc::clone(&slot),
        Box::new(|| Err(OpenError::Corrupt("planted".to_owned()))),
        retry(),
    )
    .unwrap()
    .join()
    .unwrap();
    assert!(matches!(slot.state(), State::Unprovable));
    assert!(slot.stats_json().unwrap().contains("\"state\":\"off\""));

    // Nobody but the opener holds the slot: it stops trying.
    let slot = ReplicaSlot::opening();
    let opener = start_open(
        Arc::clone(&slot),
        Box::new(|| Err(OpenError::Locked)),
        retry(),
    )
    .unwrap();
    drop(slot);
    assert!(wait_for(|| opener.is_finished()));
}

// docs/specs/ebs-drain-quorum AC-2
#[test]
fn a_leaving_replica_answers_off_to_incarnation_and_still_serves_open_epochs() {
    let dir = TempDir::new("quorum-leaving");
    let slot = ReplicaSlot::with(State::Open(Arc::new(open_in(&dir, "served"))));
    let h = ReplicaHandler::new(Arc::clone(&slot), budget(256 << 20));
    let incarnation = || {
        let reply = call(&h, INCARNATION_ACTION, |o| {
            IncarnationRequest::default().write(o)
        })
        .unwrap();
        IncarnationResponse::read(&mut Input::new(&reply))
            .unwrap()
            .0
    };
    let id = incarnation().unwrap();
    let first = append(&h, APPEND_ACTION, &run_request(1, 0, id, vec![b"zero"]));
    assert_eq!(first.through, Some(0));
    assert!(!slot.leaving());
    assert!(slot.advertises());
    slot.leave();
    assert!(slot.leaving());
    assert!(!slot.advertises(), "the lease drops its quorum flag");
    assert_eq!(incarnation(), Err(LogFailure::Off), "no new epoch picks it");
    // An epoch it does not hold yet is refused, whatever the writer's view.
    let fresh = append(&h, APPEND_ACTION, &run_request(2, 0, id, vec![b"zero"]));
    assert_eq!(
        (fresh.through, fresh.failure),
        (None, Some(LogFailure::Off))
    );
    // An epoch it already holds goes on with three copies until rolled.
    let next = append(&h, APPEND_ACTION, &run_request(1, 1, id, vec![b"one"]));
    assert_eq!((next.through, next.failure), (Some(1), None));
    let SealResponse(sealed) = seal(&h, 1);
    assert_eq!(sealed.unwrap().last, Some(1));
}
