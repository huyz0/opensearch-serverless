//! Dynamic mapping updates: the request a Java primary writes, then each
//! way a grower ends, against a scripted manager and settled state.

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use oss_testkit::stock_fixtures::Kind;
use oss_transport::client::CallError;
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::stream::{Input, Output, TaskId};
use oss_transport::version::WireVersion;
use oss_writer::mapping::Mapping;

use super::super::data_plane::Settled;
use super::broadcast_tests::{live, message};
use super::mapping_put::{AUTO_PUT, AutoPut, Cluster, GrowError, Put, request};

const SHORT: Duration = Duration::from_millis(300);

fn mapping(json: &str) -> Mapping {
    Mapping::from_descriptor(Some(json)).unwrap()
}

fn field(name: &str, kind: &str) -> Mapping {
    mapping(&format!(
        "{{\"properties\":{{\"{name}\":{{\"type\":\"{kind}\"}}}}}}"
    ))
}

#[test]
fn the_request_is_the_one_a_java_primary_wrote() {
    let set = live();
    let entry = set
        .frames(AUTO_PUT, Kind::Request)
        .next()
        .expect("a recorded auto_put");
    let java = message(&set, entry);
    let mut input = Input::new(&java);
    TaskId::read(&mut input).unwrap();
    // Java's parent task, then the request; ours has no parent task.
    let mut expected = Vec::new();
    TaskId::EMPTY
        .write(&mut Output::new(&mut expected, 64))
        .unwrap();
    expected.extend_from_slice(input.rest());
    let mut ours = Vec::new();
    request(
        &mut Output::new(&mut ours, 1 << 20),
        "rig-a",
        "KwCW7bEWSQ62RoZM7Du4Yg",
        &field("fresh_field", "long"),
    )
    .unwrap();
    assert_eq!(ours, expected);
}

fn manager(name: &str) -> DiscoveryNode {
    DiscoveryNode {
        name: name.into(),
        id: name.into(),
        ephemeral_id: name.into(),
        host_name: "127.0.0.1".into(),
        host_address: "127.0.0.1".into(),
        address: TransportAddress {
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            host: "127.0.0.1".into(),
            port: 9300,
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: Vec::new(),
        version: WireVersion::SHELL,
    }
}

/// The cluster as the scripted states left it.
#[derive(Default)]
struct State {
    manager: Option<DiscoveryNode>,
    mapping: Option<Mapping>,
}

struct Scripted(Mutex<State>);

impl Cluster for Scripted {
    fn manager(&self) -> Option<DiscoveryNode> {
        self.0.lock().unwrap().manager.clone()
    }

    fn mapping(&self, index: &str, uuid: &str) -> Option<Arc<Mapping>> {
        assert_eq!((index, uuid), ("logs", "u1"));
        self.0.lock().unwrap().mapping.clone().map(Arc::new)
    }
}

/// What the manager does with one update: answer, then publish a state.
enum Step {
    /// Takes it; the state settled next holds the mapping given, if any.
    Take(Option<Mapping>),
    /// Fails it.
    Fail(CallError),
    /// Takes it once `go` is set, counting the calls waiting meanwhile.
    Hold,
}

struct Manager {
    steps: Mutex<VecDeque<Step>>,
    asked: Mutex<Vec<(String, Vec<u8>)>>,
    cluster: Arc<Scripted>,
    settled: Arc<Settled>,
    version: AtomicUsize,
    go: AtomicBool,
    holding: AtomicUsize,
    most: AtomicUsize,
}

impl Manager {
    /// Publishes a state: the cluster as `change` leaves it, settled.
    fn publish(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.cluster.0.lock().unwrap());
        let version = self
            .version
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        self.settled.set(i64::try_from(version).unwrap());
    }
}

impl Put for Manager {
    fn put(
        &self,
        to: &DiscoveryNode,
        body: &[u8],
        _: Instant,
        give_up: &dyn Fn() -> bool,
    ) -> Result<(), CallError> {
        self.asked
            .lock()
            .unwrap()
            .push((to.id.clone(), body.to_vec()));
        let step = self.steps.lock().unwrap().pop_front();
        match step.unwrap_or(Step::Take(None)) {
            Step::Take(mapping) => {
                if let Some(mapping) = mapping {
                    self.publish(|s| s.mapping = Some(mapping));
                } else {
                    self.publish(|_| {});
                }
                Ok(())
            }
            Step::Fail(e) => Err(e),
            Step::Hold => {
                let now = self
                    .holding
                    .fetch_add(1, Ordering::SeqCst)
                    .saturating_add(1);
                self.most.fetch_max(now, Ordering::SeqCst);
                while !self.go.load(Ordering::SeqCst) {
                    if give_up() {
                        self.holding.fetch_sub(1, Ordering::SeqCst);
                        return Err(CallError::Timeout);
                    }
                    thread::sleep(Duration::from_millis(2));
                }
                self.holding.fetch_sub(1, Ordering::SeqCst);
                Ok(())
            }
        }
    }
}

struct Rig {
    manager: Arc<Manager>,
    grower: Arc<AutoPut>,
    stopping: Arc<AtomicBool>,
    wait: Duration,
}

fn rigged(held: &str, elected: bool, steps: Vec<Step>, wait: Duration) -> Rig {
    let cluster = Arc::new(Scripted(Mutex::new(State {
        manager: elected.then(|| manager("m1")),
        mapping: Some(mapping(held)),
    })));
    let settled = Arc::new(Settled::default());
    settled.set(1);
    let manager = Arc::new(Manager {
        steps: Mutex::new(steps.into()),
        asked: Mutex::new(Vec::new()),
        cluster: Arc::clone(&cluster),
        settled: Arc::clone(&settled),
        version: AtomicUsize::new(1),
        go: AtomicBool::new(false),
        holding: AtomicUsize::new(0),
        most: AtomicUsize::new(0),
    });
    let stopping = Arc::new(AtomicBool::new(false));
    let grower = Arc::new(AutoPut::new(
        cluster,
        Arc::clone(&manager) as Arc<dyn Put>,
        &settled,
        {
            let stopping = Arc::clone(&stopping);
            Arc::new(move || stopping.load(Ordering::SeqCst))
        },
    ));
    Rig {
        manager,
        grower,
        stopping,
        wait,
    }
}

const HELD: &str = r#"{"properties":{"msg":{"type":"text"}}}"#;
const GROWN: &str = r#"{"properties":{"msg":{"type":"text"},"n":{"type":"long"}}}"#;

impl Rig {
    fn grow(&self) -> Result<(), GrowError> {
        self.grow_field(&field("n", "long"))
    }

    fn grow_field(&self, addition: &Mapping) -> Result<(), GrowError> {
        self.grower.grow("logs", "u1", addition, until(self.wait))
    }

    fn asked(&self) -> usize {
        self.manager.asked.lock().unwrap().len()
    }
}

fn remote(id: i32, message: &str) -> RemoteException {
    RemoteException {
        kind: Some(ExceptionKind::OpenSearch(id)),
        message: Some(message.to_owned()),
        complete: true,
        ..RemoteException::default()
    }
}

fn id(e: &GrowError) -> Option<ExceptionKind> {
    e.exception().kind
}

#[test]
fn fields_already_held_ask_nothing() {
    let rig = rigged(GROWN, true, Vec::new(), SHORT);
    rig.grow().unwrap();
    assert_eq!(rig.asked(), 0);
}

#[test]
fn a_taken_update_returns_once_the_settled_state_holds_it() {
    let rig = rigged(HELD, true, vec![Step::Take(Some(mapping(GROWN)))], SHORT);
    rig.grow().unwrap();
    let asked = rig.manager.asked.lock().unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].0, "m1");
    let mut expected = Vec::new();
    request(
        &mut Output::new(&mut expected, 1 << 20),
        "logs",
        "u1",
        &field("n", "long"),
    )
    .unwrap();
    assert_eq!(asked[0].1, expected);
}

#[test]
fn a_newer_state_still_without_the_fields_asks_again() {
    let steps = vec![Step::Take(None), Step::Take(Some(mapping(GROWN)))];
    let rig = rigged(HELD, true, steps, SHORT);
    rig.grow().unwrap();
    assert_eq!(rig.asked(), 2);
}

#[test]
fn a_lost_manager_is_asked_again_on_a_newer_state() {
    let steps = vec![
        Step::Fail(CallError::Remote(remote(144, "no longer the manager"))),
        Step::Take(Some(mapping(GROWN))),
    ];
    let rig = rigged(HELD, true, steps, Duration::from_secs(10));
    let manager = Arc::clone(&rig.manager);
    let publisher = thread::spawn(move || {
        while manager.asked.lock().unwrap().is_empty() {
            thread::sleep(Duration::from_millis(2));
        }
        manager.publish(|s| s.manager = Some(super::mapping_put_tests::manager("m2")));
    });
    rig.grow().unwrap();
    publisher.join().unwrap();
    let asked = rig.manager.asked.lock().unwrap();
    let to: Vec<_> = asked.iter().map(|(to, _)| to.as_str()).collect();
    assert_eq!(to, ["m1", "m2"]);
}

#[test]
fn a_refusal_fails_with_the_managers_exception() {
    let refusal = remote(37, "mapper [n] cannot be changed");
    let steps = vec![Step::Fail(CallError::Remote(refusal.clone()))];
    let rig = rigged(HELD, true, steps, SHORT);
    let e = rig.grow().unwrap_err();
    assert_eq!(e.exception(), refusal, "{e:?}");
    assert_eq!(rig.asked(), 1);
}

#[test]
fn a_field_held_under_another_type_or_with_multi_fields_is_held() {
    // Another write mapped it first: the writer parses again against it.
    let rig = rigged(
        r#"{"properties":{"n":{"type":"keyword"}}}"#,
        true,
        Vec::new(),
        SHORT,
    );
    rig.grow().unwrap();
    // Java's mapping of a dynamic string, against the writer's own.
    let java = r#"{"properties":{"msg":{"type":"text","fields":{"keyword":{"type":"keyword","ignore_above":256}}}}}"#;
    let rig = rigged(java, true, Vec::new(), SHORT);
    rig.grow_field(&mapping(java)).unwrap();
    assert_eq!(rig.asked(), 0);
    // A multi-field the held mapping lacks is asked for.
    let rig = rigged(
        r#"{"properties":{"msg":{"type":"text"}}}"#,
        true,
        Vec::new(),
        SHORT,
    );
    let e = rig.grow_field(&mapping(java)).unwrap_err();
    assert!(matches!(e, GrowError::TimedOut), "{e:?}");
    assert!(rig.asked() >= 1);
}

#[test]
fn transport_failures_java_retries_are_asked_again_and_others_fail() {
    let steps = vec![
        Step::Fail(CallError::Unreached),
        Step::Fail(CallError::Remote(remote(9, "the manager is closing"))),
        Step::Take(Some(mapping(GROWN))),
    ];
    let rig = rigged(HELD, true, steps, Duration::from_secs(10));
    let manager = Arc::clone(&rig.manager);
    let publisher = thread::spawn(move || {
        for asked in 1..=2 {
            while manager.asked.lock().unwrap().len() < asked {
                thread::sleep(Duration::from_millis(2));
            }
            manager.publish(|_| {});
        }
    });
    rig.grow().unwrap();
    publisher.join().unwrap();
    assert_eq!(rig.asked(), 3);

    for (failure, kind) in [
        (CallError::TooLarge, ExceptionKind::Jdk(14)),
        (
            CallError::Unauthorized(remote(77, "forbidden")),
            ExceptionKind::OpenSearch(77),
        ),
    ] {
        let rig = rigged(HELD, true, vec![Step::Fail(failure)], SHORT);
        let e = rig.grow().unwrap_err();
        assert!(matches!(e, GrowError::Refused(_)), "{e:?}");
        assert_eq!(id(&e), Some(kind));
        assert_eq!(rig.asked(), 1);
    }
}

#[test]
fn no_manager_or_no_state_holding_the_fields_fail_at_the_deadline() {
    let rig = rigged(HELD, false, Vec::new(), SHORT);
    let e = rig.grow().unwrap_err();
    assert!(matches!(e, GrowError::NoManager(None)), "{e:?}");
    assert_eq!(id(&e), Some(ExceptionKind::OpenSearch(3)));
    assert_eq!(rig.asked(), 0);

    // Taken, but every state settled after lacks the fields.
    let rig = rigged(HELD, true, Vec::new(), SHORT);
    let e = rig.grow().unwrap_err();
    assert!(matches!(e, GrowError::TimedOut), "{e:?}");
    assert_eq!(id(&e), Some(ExceptionKind::OpenSearch(37)));
    assert_eq!(
        e.exception().message.as_deref(),
        Some("timed out while waiting for a dynamic mapping update")
    );
    assert!(rig.asked() >= 2, "asked again on each newer state");
}

#[test]
fn a_stopping_node_or_a_gone_index_ends_the_wait() {
    let rig = rigged(HELD, false, Vec::new(), Duration::from_secs(30));
    let stopping = Arc::clone(&rig.stopping);
    let stopper = thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        stopping.store(true, Ordering::SeqCst);
    });
    let began = Instant::now();
    let e = rig.grow().unwrap_err();
    stopper.join().unwrap();
    assert!(matches!(e, GrowError::Closing), "{e:?}");
    assert_eq!(id(&e), Some(ExceptionKind::OpenSearch(9)));
    assert!(began.elapsed() < Duration::from_secs(5));

    let rig = rigged(HELD, true, Vec::new(), SHORT);
    rig.manager.publish(|s| s.mapping = None);
    let e = rig.grow().unwrap_err();
    assert_eq!(id(&e), Some(ExceptionKind::OpenSearch(16)), "{e:?}");
}

#[test]
fn at_most_ten_updates_are_asked_at_once() {
    let steps = (0..12).map(|_| Step::Hold).collect();
    let rig = rigged(HELD, true, steps, Duration::from_secs(30));
    let growers: Vec<_> = (0..12)
        .map(|_| {
            let grower = Arc::clone(&rig.grower);
            thread::spawn(move || {
                grower.grow(
                    "logs",
                    "u1",
                    &field("n", "long"),
                    until(Duration::from_secs(30)),
                )
            })
        })
        .collect();
    let deadline = Instant::now().checked_add(Duration::from_secs(10)).unwrap();
    while rig.manager.holding.load(Ordering::SeqCst) < 10 {
        assert!(Instant::now() < deadline, "ten never asked");
        thread::sleep(Duration::from_millis(5));
    }
    thread::sleep(Duration::from_millis(50));
    assert_eq!(rig.manager.most.load(Ordering::SeqCst), 10);
    rig.manager.publish(|s| s.mapping = Some(mapping(GROWN)));
    rig.manager.go.store(true, Ordering::SeqCst);
    for grower in growers {
        grower.join().unwrap().unwrap();
    }
}

#[test]
fn a_write_waiting_for_a_turn_past_its_deadline_finds_no_manager() {
    let steps = (0..10).map(|_| Step::Hold).collect();
    let rig = rigged(HELD, true, steps, SHORT);
    let holders: Vec<_> = (0..10)
        .map(|_| {
            let grower = Arc::clone(&rig.grower);
            thread::spawn(move || {
                grower.grow(
                    "logs",
                    "u1",
                    &field("n", "long"),
                    until(Duration::from_secs(30)),
                )
            })
        })
        .collect();
    while rig.manager.holding.load(Ordering::SeqCst) < 10 {
        thread::sleep(Duration::from_millis(2));
    }
    let e = rig.grow().unwrap_err();
    assert!(matches!(e, GrowError::NoManager(None)), "{e:?}");
    rig.manager.publish(|s| s.mapping = Some(mapping(GROWN)));
    rig.manager.go.store(true, Ordering::SeqCst);
    for holder in holders {
        holder.join().unwrap().unwrap();
    }
}

/// The deadline `wait` from now.
fn until(wait: Duration) -> Instant {
    Instant::now().checked_add(wait).unwrap()
}
