//! A group that does not answer is not asked again for a moment
//! (`#[cfg(test)]`, docs/specs/ebs-state-role AC-35).

use super::*;
use crate::state_role::link::LinkError;
use oss_state::command::{Query, Reply};
use oss_state::store::Exchange;
use oss_state::wire::Request;
use oss_transport::actions::state::StateFrame;

struct Down;

impl Peer for Down {
    fn call(
        &self,
        _node: &str,
        _action: &'static str,
        _frame: &StateFrame,
        _timeout: Duration,
    ) -> Result<Vec<u8>, LinkError> {
        Err(LinkError::Unreachable)
    }
}

#[test]
fn after_a_call_runs_out_its_deadline_the_next_fails_at_once() {
    let group = Group::new(
        GROUP,
        vec![(0, "n0".to_owned())],
        Arc::new(Down),
        ClientSettings {
            deadline: Duration::from_millis(300),
            attempt: Duration::from_millis(100),
            backoff: Duration::from_millis(5),
            cooldown: Duration::from_secs(5),
            ..ClientSettings::default()
        },
    );
    let ask = Request::Query(Query::Range);
    let started = Instant::now();
    assert_eq!(group.exchange(&ask), None);
    assert!(started.elapsed() >= Duration::from_millis(100));
    let second = Instant::now();
    assert_eq!(group.exchange(&ask), None::<Reply>);
    assert!(
        second.elapsed() < Duration::from_millis(50),
        "{:?}",
        second.elapsed()
    );
}

#[test]
fn a_service_that_stopped_answers_calls_and_messages_at_once() {
    let cluster = Cluster::new("stopped", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let service = cluster.members[1].slot.get().expect("service");
    service.stop();
    let started = Instant::now();
    let reply = service.call(Request::Query(Query::Range), Duration::from_secs(10));
    assert!(matches!(reply, Reply::NotLeader(None)), "{reply:?}");
    assert!(started.elapsed() < Duration::from_secs(2));
    let reply = service.call(Request::Op(oss_state::Op::Noop), Duration::from_secs(10));
    assert!(matches!(reply, Reply::NotLeader(None)), "{reply:?}");
    assert!(!service.recv(
        0,
        oss_state::Msg::PreVoteReply {
            term: 1,
            granted: false
        }
    ));
}
