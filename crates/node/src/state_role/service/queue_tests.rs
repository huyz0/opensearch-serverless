//! The byte bounds of a driver's queues (`#[cfg(test)]`, docs/specs/ebs-state-role AC-42).

use super::bounds::{admits, call_bytes};
use super::*;
use oss_state::host::Host;
use oss_state::{Entry, Op};
use std::sync::Condvar;

#[test]
fn a_queue_takes_what_fits_and_a_big_one_alone() {
    assert!(admits(3, 10, 5, 15));
    assert!(!admits(3, 10, 6, 15));
    // Empty: whatever its size, or it could never be taken.
    assert!(admits(0, 0, 1 << 30, 15));
    // Not empty with a huge item held: the next waits.
    assert!(!admits(1, 1 << 30, 1, 15));
    assert!(!admits(1, usize::MAX, usize::MAX, usize::MAX - 1));
}

#[test]
fn a_message_weighs_its_entries_and_its_snapshot_piece() {
    let small = Msg::PreVoteReply {
        term: 1,
        granted: true,
    };
    let entry = |n: usize| Entry {
        term: 1,
        index: 1,
        op: Op::Create {
            key: "k".into(),
            value: vec![0; n],
            rand: 0,
        },
    };
    let append = |n: usize| Msg::Append {
        term: 1,
        prev_index: 0,
        prev_term: 0,
        entries: vec![entry(n)],
        commit: 0,
        ctx: 0,
    };
    assert!(append(1 << 20).bytes() > 1 << 20);
    assert!(append(1 << 20).bytes() > append(10).bytes());
    assert!(small.bytes() < 200);
    let chunk = Msg::SnapChunk {
        term: 1,
        index: 1,
        snap_term: 1,
        offset: 0,
        data: vec![0; 4096],
        done: false,
    };
    assert!(chunk.bytes() >= 4096);
}

#[test]
fn a_query_weighs_the_keys_it_carries() {
    let list = |n: usize| {
        call_bytes(&Request::Query(oss_state::Query::List {
            prefix: "p".repeat(n),
            start_after: Some("s".repeat(n)),
            max: 1,
        }))
    };
    assert!(list(1 << 20) >= 2 << 20);
    assert_eq!(list(0), 256);
    assert_eq!(
        call_bytes(&Request::Query(oss_state::Query::Get { key: "k".into() })),
        257
    );
}

// A driver that sits in its first callback until released, so what is sent
// meanwhile waits in the queues.
struct Held(Arc<(Mutex<bool>, Condvar)>);

impl Outbound for Held {
    fn send(&self, _to: NodeId, _body: Vec<u8>) {}

    fn members(&self, _m: &oss_state::members::Members, _own: NodeId) {
        let (open, cv) = &*self.0;
        let mut open = open.lock().unwrap();
        while !*open {
            open = cv.wait(open).unwrap();
        }
    }
}

fn append(n: usize) -> Msg {
    Msg::Append {
        term: 1,
        prev_index: 0,
        prev_term: 0,
        entries: vec![Entry {
            term: 1,
            index: 1,
            op: Op::Create {
                key: "k".into(),
                value: vec![0; n],
                rand: 0,
            },
        }],
        commit: 0,
        ctx: 0,
    }
}

#[test]
fn a_full_byte_queue_turns_the_next_message_and_call_away_and_a_big_one_goes_alone() {
    let dir = std::env::temp_dir().join(format!("oss-queue-bytes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let host = Host::open(
        0,
        vec![0],
        oss_state::Config::default(),
        oss_state::host::Settings::default(),
        oss_state::fsdisk::FsDisk::open(&dir).unwrap(),
    )
    .unwrap();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let service = Arc::new(
        Service::start(
            host,
            Arc::new(Held(Arc::clone(&gate))),
            ServiceSettings {
                queue_bytes: 1 << 20,
                ..ServiceSettings::default()
            },
        )
        .unwrap(),
    );
    // Peer messages: the first is taken (the queue was empty), the second
    // would pass the cap, a small one still fits under it.
    assert!(service.recv(1, append(600 << 10)));
    assert!(!service.recv(1, append(600 << 10)));
    assert!(service.recv(1, append(10)));
    // Calls: the same, with the waiting caller on a thread of its own.
    let big = |n: usize| {
        Request::Op(Op::Create {
            key: "c".into(),
            value: vec![0; n],
            rand: 1,
        })
    };
    let first = {
        let s = Arc::clone(&service);
        std::thread::spawn(move || s.call(big(600 << 10), Duration::from_secs(3)))
    };
    // Give the first call time to queue.
    std::thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    assert!(matches!(
        service.call(big(600 << 10), Duration::from_secs(3)),
        Reply::Busy
    ));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "refused at once"
    );
    // Released, the driver takes both queues whole and the counters start
    // again: the same sends are accepted.
    {
        let (open, cv) = &*gate;
        *open.lock().unwrap() = true;
        cv.notify_all();
    }
    let _ = first.join();
    let until = Instant::now() + Duration::from_secs(10);
    while !service.recv(1, append(600 << 10)) {
        assert!(Instant::now() < until, "the queue never drained");
        std::thread::sleep(Duration::from_millis(20));
    }
    service.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

struct Panics;

impl Outbound for Panics {
    fn send(&self, _to: NodeId, _body: Vec<u8>) {}

    fn members(&self, _m: &oss_state::members::Members, _own: NodeId) {
        panic!("a driver that panics");
    }
}

#[test]
fn a_driver_that_panics_counts_as_failed_and_turns_calls_away() {
    let dir = std::env::temp_dir().join(format!("oss-queue-panic-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let host = Host::open(
        0,
        vec![0],
        oss_state::Config::default(),
        oss_state::host::Settings::default(),
        oss_state::fsdisk::FsDisk::open(&dir).unwrap(),
    )
    .unwrap();
    let service = Service::start(host, Arc::new(Panics), ServiceSettings::default()).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while !service.failed() {
        assert!(Instant::now() < until, "a panic was not noticed");
        std::thread::sleep(Duration::from_millis(10));
    }
    let started = Instant::now();
    assert!(matches!(
        service.call(
            Request::Query(oss_state::Query::Range),
            Duration::from_secs(10)
        ),
        Reply::NotLeader(None)
    ));
    assert!(started.elapsed() < Duration::from_secs(2));
    let _ = std::fs::remove_dir_all(&dir);
}
