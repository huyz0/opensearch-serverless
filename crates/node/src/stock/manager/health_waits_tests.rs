use std::net::SocketAddr;
use std::time::Duration;

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_stock_cluster_state::ClusterState;
use oss_stock_wire::cluster_health::actions::HEALTH;
use oss_stock_wire::cluster_health::{ClusterHealthRequest, ClusterHealthResponse};
use oss_stock_wire::common::TimeValue;
use oss_transport::client::{Call, CallError, Client, ClientConfig, PeerId};
use oss_transport::exception::ExceptionKind;
use oss_transport::node::TransportAddress;
use oss_transport::server::{Handler, Handlers, Server, ServerConfig};
use oss_transport::stream::Input;

use super::super::super::rest::health::compute::tests::recorded;
use super::super::super::rest::health::from_wire_request as request;
use super::super::Out;
use super::super::serve_health::HealthCheck;
use super::super::serve_term::note;
use super::*;

fn budget() -> MemoryBudget {
    let bytes = 64 << 20;
    MemoryBudget::new(
        &BudgetConfig::new(bytes)
            .with_pool(Pool::Transport, bytes)
            .unwrap(),
    )
}

/// A leader's health handler behind a real server, and a client of it.
struct Rig {
    mode: Arc<Answering>,
    committed: Arc<Committed>,
    _server: Server,
    client: Client,
    peer: PeerId,
}

impl Rig {
    fn start(state: ClusterState) -> Self {
        Self::holding(MAX_WAITS, state)
    }

    fn holding(max: usize, state: ClusterState) -> Self {
        let mode = Arc::new(Answering::default());
        mode.set(Unserved::Leading);
        let committed = Arc::new(Committed::default());
        committed.applied(Arc::new(state.clone()));
        let health = HealthCheck {
            mode: Arc::clone(&mode),
            committed: Arc::clone(&committed),
            waits: Waits::holding(max, Arc::clone(&mode), Arc::clone(&committed)),
        };
        let mut handlers = Handlers::new();
        handlers.insert(HEALTH.to_owned(), Arc::new(health) as Arc<dyn Handler>);
        let port = oss_testkit::ports::spare_port();
        let address = SocketAddr::from(([127, 0, 0, 1], port));
        let id = state.nodes.cluster_manager.clone().unwrap();
        let mut node = state.nodes.nodes.get(&id).unwrap().clone();
        node.address = TransportAddress {
            ip: address.ip(),
            host: address.ip().to_string(),
            port: i32::from(port),
        };
        let config = ServerConfig::new(node.clone(), &state.cluster_name, 8);
        let server = Server::bind(address, config, budget(), handlers).unwrap();
        Self {
            mode,
            committed,
            _server: server,
            client: Client::new(ClientConfig::default(), budget()),
            peer: PeerId {
                address,
                ephemeral_id: Some(node.ephemeral_id),
                zone: None,
            },
        }
    }

    fn ask(&self, r: &ClusterHealthRequest) -> Result<ClusterHealthResponse, CallError> {
        let call = Call {
            action: HEALTH,
            headers: &[],
            compress: false,
            deadline: deadline(Duration::from_secs(30)),
        };
        let mut body = Vec::new();
        r.write(&mut Output::new(&mut body, 1 << 16)).unwrap();
        let answer = self.client.call(&self.peer, call, |out| out.bytes(&body))?;
        Ok(ClusterHealthResponse::read(&mut Input::new(answer.message())).unwrap())
    }
}

fn green_wait(timeout: TimeValue) -> ClusterHealthRequest {
    let mut r = request();
    r.wait_for_status = Some(0);
    r.timeout = timeout;
    r
}

#[test]
fn a_wait_is_answered_when_a_later_state_meets_it() {
    let rig = Rig::start(recorded(16));
    std::thread::scope(|scope| {
        let asked = scope.spawn(|| {
            rig.ask(&green_wait(TimeValue {
                duration: 20,
                unit: 3,
            }))
        });
        std::thread::sleep(Duration::from_millis(200));
        assert!(!asked.is_finished(), "yellow: it waits");
        // As the driver does: the slot, then the wake.
        note(&rig.mode, &Out::Apply(Arc::new(recorded(9))));
        rig.committed.applied(Arc::new(recorded(9)));
        let woken = Instant::now();
        rig.mode.wake.poke();
        let answer = asked.join().unwrap().unwrap();
        assert!(
            woken.elapsed() < IDLE / 2,
            "answered on the wake, not the idle check: {:?}",
            woken.elapsed()
        );
        assert!(!answer.timed_out);
        assert_eq!(answer.status, 0, "green");
    });
}

#[test]
fn a_wait_out_of_time_is_answered_timed_out_with_the_last_state() {
    let rig = Rig::start(recorded(16));
    let started = Instant::now();
    let answer = rig.ask(&green_wait(TimeValue::millis(300))).unwrap();
    assert!(answer.timed_out);
    assert_eq!(answer.status, 1, "yellow");
    assert!(started.elapsed() >= Duration::from_millis(300));
    let now = rig.ask(&green_wait(TimeValue::millis(0))).unwrap();
    assert!(now.timed_out, "no time to wait: answered at once");
}

#[test]
fn a_wait_for_events_ends_once_the_queue_empties() {
    let rig = Rig::start(recorded(9));
    rig.mode.set_load((2, 1_500, 3));
    let mut r = request();
    r.wait_for_events = Some(5);
    r.timeout = TimeValue {
        duration: 20,
        unit: 3,
    };
    std::thread::scope(|scope| {
        let asked = scope.spawn(|| rig.ask(&r));
        std::thread::sleep(Duration::from_millis(200));
        assert!(!asked.is_finished(), "two tasks pending");
        rig.mode.set_load((0, 0, 3));
        let answer = asked.join().unwrap().unwrap();
        assert!(!answer.timed_out);
        assert_eq!(answer.pending_tasks, 0);
        assert_eq!(answer.in_flight_fetch, 3);
    });
    rig.mode.set_load((2, 1_500, 0));
    let answer = rig.ask(&request()).unwrap();
    assert_eq!(answer.pending_tasks, 2);
    assert_eq!(
        answer.task_max_waiting,
        TimeValue {
            duration: 1_500_000_000,
            unit: 0
        },
        "nanoseconds, as Java"
    );
}

#[test]
fn a_wait_is_refused_for_a_retry_once_this_node_stops_leading() {
    let rig = Rig::start(recorded(16));
    std::thread::scope(|scope| {
        let asked = scope.spawn(|| {
            rig.ask(&green_wait(TimeValue {
                duration: 20,
                unit: 3,
            }))
        });
        std::thread::sleep(Duration::from_millis(200));
        rig.mode.set(Unserved::HandingOn);
        rig.mode.wake.poke();
        match asked.join().unwrap() {
            Err(CallError::Remote(e)) => {
                assert_eq!(e.root().kind, Some(ExceptionKind::OpenSearch(9)));
            }
            other => panic!("{other:?}"),
        }
    });
    match rig.ask(&request()) {
        Err(CallError::Remote(e)) => assert_eq!(e.root().kind, Some(ExceptionKind::OpenSearch(9))),
        other => panic!("not leading: {other:?}"),
    }
}

#[test]
fn waits_are_refused_for_a_retry_when_the_node_stops_and_after() {
    let rig = Rig::start(recorded(16));
    let not_leading = |answer: Result<ClusterHealthResponse, CallError>| match answer {
        Err(CallError::Remote(e)) => e.root().kind == Some(ExceptionKind::OpenSearch(9)),
        other => panic!("{other:?}"),
    };
    std::thread::scope(|scope| {
        let asked = scope.spawn(|| {
            rig.ask(&green_wait(TimeValue {
                duration: 20,
                unit: 3,
            }))
        });
        std::thread::sleep(Duration::from_millis(200));
        rig.committed.close();
        assert!(
            not_leading(asked.join().unwrap()),
            "NodeClosedException, as Java's observer"
        );
    });
    assert!(
        not_leading(rig.ask(&green_wait(TimeValue {
            duration: 20,
            unit: 3
        }))),
        "no thread left to answer a later wait"
    );
}

#[test]
fn a_wait_past_the_bound_is_rejected_and_the_held_one_still_answered() {
    let rig = Rig::holding(1, recorded(16));
    std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            rig.ask(&green_wait(TimeValue {
                duration: 20,
                unit: 3,
            }))
        });
        std::thread::sleep(Duration::from_millis(200));
        match rig.ask(&green_wait(TimeValue {
            duration: 20,
            unit: 3,
        })) {
            Err(CallError::Remote(e)) => {
                assert_eq!(
                    e.root().kind,
                    Some(ExceptionKind::Jdk(18)),
                    "rejected: {e:?}"
                );
            }
            other => panic!("past the bound: {other:?}"),
        }
        rig.committed.applied(Arc::new(recorded(9)));
        rig.mode.wake.poke();
        assert!(!first.join().unwrap().unwrap().timed_out);
    });
}
