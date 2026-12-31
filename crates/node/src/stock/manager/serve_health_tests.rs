use oss_stock_wire::cluster_health::ClusterHealthResponse;
use oss_transport::frame::VariableHeader;
use oss_transport::version::WireVersion;

use super::super::super::rest::health::compute::tests::recorded;
use super::super::super::rest::health::from_wire_request as request;
use super::*;

fn check(state: Option<ClusterState>) -> HealthCheck {
    let mode = Arc::new(Answering::default());
    let committed = Arc::new(Committed::default());
    if let Some(state) = state {
        mode.set(Unserved::Leading);
        committed.applied(Arc::new(state));
    }
    HealthCheck {
        waits: super::super::health_waits::Waits::new(Arc::clone(&mode), Arc::clone(&committed)),
        mode,
        committed,
    }
}

fn ask(check: &HealthCheck, body: &[u8]) -> Result<ClusterHealthResponse, RemoteException> {
    let variable = VariableHeader::default();
    let request = Request {
        action: oss_stock_wire::cluster_health::actions::HEALTH,
        variable: &variable,
        message: body,
        version: WireVersion::SHELL,
    };
    let mut bytes = Vec::new();
    check.handle(&request, &mut Output::new(&mut bytes, 1 << 20))?;
    Ok(ClusterHealthResponse::read(&mut Input::new(&bytes)).unwrap())
}

fn body(r: &ClusterHealthRequest) -> Vec<u8> {
    let mut bytes = Vec::new();
    r.write(&mut Output::new(&mut bytes, 1 << 16)).unwrap();
    bytes
}

#[test]
fn a_leader_answers_the_health_of_its_applied_state() {
    let leader = check(Some(recorded(16)));
    leader.mode.set_load((3, 250, 1));
    let mut r = request();
    r.level = oss_stock_wire::cluster_health::level::SHARDS;
    let answer = ask(&leader, &body(&r)).unwrap();
    assert_eq!(answer.status, 1, "yellow");
    assert!(!answer.timed_out);
    assert_eq!(answer.state.nodes, 3);
    assert!(answer.state.has_cluster_manager);
    assert_eq!((answer.pending_tasks, answer.in_flight_fetch), (3, 1));
    assert_eq!(
        answer.task_max_waiting,
        TimeValue {
            duration: 250_000_000,
            unit: 0
        },
        "nanoseconds, as Java"
    );
    let ro = answer
        .state
        .indices
        .iter()
        .find(|i| i.index == "ro-000001")
        .unwrap();
    assert_eq!(ro.status, 1);
    assert_eq!(ro.unassigned, 1);
    assert_eq!(ro.shards.len(), 1);
    assert!(!ro.shards[0].primary_active, "initializing");
    assert!((answer.state.active_shards_percent - 4.0 / 6.0 * 100.0).abs() < 1e-9);
}

#[test]
fn a_wait_with_no_way_to_answer_later_is_rejected_and_one_with_no_time_answers_now() {
    let leader = check(Some(recorded(16)));
    let mut r = request();
    r.wait_for_status = Some(0);
    let e = ask(&leader, &body(&r)).unwrap_err();
    assert_eq!(e.kind, Some(ExceptionKind::Jdk(18)), "rejected: {e:?}");
    r.timeout = TimeValue::millis(0);
    assert!(ask(&leader, &body(&r)).unwrap().timed_out);
    r = request();
    r.wait_for_events = Some(5);
    leader.mode.set_load((1, 0, 0));
    assert!(
        ask(&leader, &body(&r)).is_err(),
        "a task pending: it would wait"
    );
    leader.mode.set_load((0, 0, 0));
    assert!(
        !ask(&leader, &body(&r)).unwrap().timed_out,
        "an empty queue"
    );
}

#[test]
fn a_member_that_does_not_lead_or_a_bad_request_is_refused() {
    let follower = check(None);
    let e = ask(&follower, &body(&request())).unwrap_err();
    assert_eq!(e.kind, Some(ExceptionKind::OpenSearch(NODE_CLOSED)));
    let leader = check(Some(recorded(9)));
    let e = ask(&leader, &[1, 2, 3]).unwrap_err();
    assert_eq!(e.kind, Some(ExceptionKind::Jdk(ILLEGAL_ARGUMENT)));
    let mut r = request();
    r.level = oss_stock_wire::cluster_health::level::AWARENESS_ATTRIBUTES;
    let e = ask(&leader, &body(&r)).unwrap_err();
    assert!(e.message.unwrap().contains("awareness_attributes"));
    r = request();
    r.indices = vec!["logs-*".to_owned()];
    assert!(
        ask(&leader, &body(&r)).is_err(),
        "a pattern is not resolved here"
    );
}

#[test]
fn an_answer_past_the_frame_is_refused() {
    let leader = check(Some(recorded(9)));
    let state = leader.committed.get().unwrap();
    let checked = Ask::from_wire(&request())
        .unwrap()
        .check(&state, true)
        .unwrap();
    let mut bytes = Vec::new();
    let e = write(
        &state,
        &checked,
        false,
        &leader.mode,
        &mut Output::new(&mut bytes, 4),
    )
    .unwrap_err();
    assert_eq!(e.status.as_deref(), Some("INTERNAL_SERVER_ERROR"));
}
