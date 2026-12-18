//! A data group's client over the pool: a hint naming a pool node reaches
//! it, the answering member is kept by id, and a heard member that cannot
//! be reached is asked first no more.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_state::command::Query;
use oss_state::store::Exchange;
use oss_state::wire::Request;
use oss_state::{NodeId, Reply};
use oss_transport::actions::state::StateFrame;

use super::super::link::{LinkError, Peer};
use super::super::places::Places;
use super::super::pool::{parse, target};
use super::{ClientSettings, Group};

const POOL: &[u8] = b"replicas=1,7=n7,8=n8,9=n9,10=n10";
const GROUP: u64 = 5;

struct Root;

impl Exchange for Root {
    fn exchange(&self, _request: &Request) -> Option<Reply> {
        Some(Reply::Value(Some((1, POOL.to_vec()))))
    }

    fn draw(&self) -> Option<u64> {
        Some(1)
    }
}

// Node `a` (the roster) hints `leader`; `leader`'s node answers; any other
// node does not hold the group; nodes in `dead` cannot be reached.
struct Nodes {
    leader: String,
    dead: Mutex<Vec<String>>,
    asked: Mutex<Vec<String>>,
    hint: NodeId,
}

impl Peer for Nodes {
    fn call(
        &self,
        node: &str,
        _action: &'static str,
        _frame: &StateFrame,
        _timeout: Duration,
    ) -> Result<Vec<u8>, LinkError> {
        self.asked.lock().unwrap().push(node.to_owned());
        if self.dead.lock().unwrap().iter().any(|d| d == node) {
            return Err(LinkError::Unreachable);
        }
        let reply = if node == "a" {
            Reply::NotLeader(Some(self.hint))
        } else if node == self.leader {
            Reply::Value(None)
        } else {
            return Err(LinkError::Unreachable);
        };
        let mut body = Vec::new();
        oss_state::wire::encode_reply(&reply, &mut body);
        let mut out = Vec::new();
        StateFrame {
            body,
            ..StateFrame::default()
        }
        .write(&mut oss_transport::stream::Output::new(&mut out, 1 << 20))
        .expect("frame");
        Ok(out)
    }
}

fn get(c: &Group) -> Option<Reply> {
    c.exchange(&Request::Query(Query::Get { key: "k".into() }))
}

#[test]
fn a_hint_naming_a_pool_node_outside_the_likely_ones_reaches_it_and_is_kept() {
    let pool = parse(POOL).unwrap();
    let likely: Vec<NodeId> = Places::likely(&pool, GROUP)
        .iter()
        .map(|(i, _)| *i)
        .collect();
    let hint = *pool
        .entries
        .iter()
        .map(|e| &e.id)
        .find(|i| !likely.contains(i))
        .expect("one entry beyond r + 2");
    assert_eq!(likely[0], target(&pool, GROUP, &BTreeSet::new())[0]);
    let nodes = Arc::new(Nodes {
        leader: format!("n{hint}"),
        dead: Mutex::new(Vec::new()),
        asked: Mutex::new(Vec::new()),
        hint,
    });
    let places = Arc::new(Places::over(Box::new(Root)));
    let c = Group::new(
        GROUP,
        vec![(1, "a".into())],
        Arc::clone(&nodes) as Arc<dyn Peer>,
        ClientSettings {
            backoff: Duration::from_millis(1),
            ..ClientSettings::default()
        },
    )
    .with_places(places);
    assert_eq!(get(&c), Some(Reply::Value(None)));
    let asked = nodes.asked.lock().unwrap().clone();
    assert_eq!(asked.last(), Some(&format!("n{hint}")), "{asked:?}");
    assert!(asked.contains(&"a".to_owned()));
    // The next call goes to the leader first, by id.
    nodes.asked.lock().unwrap().clear();
    assert_eq!(get(&c), Some(Reply::Value(None)));
    assert_eq!(nodes.asked.lock().unwrap().clone(), [format!("n{hint}")]);
    // The heard member dies: it is dropped from the front of the list.
    nodes.dead.lock().unwrap().push(format!("n{hint}"));
    assert!(get(&c).is_none() || c.heard.lock().unwrap().is_empty());
    assert!(c.heard.lock().unwrap().iter().all(|(i, _)| *i != hint));
}

// Node `a`, the old leader, is down; `b` and `c` still name it (quiet
// followers that have not elected yet); `c` answers once asked twice.
struct Stale {
    asked: Mutex<Vec<String>>,
    // How `a` fails.
    fails: LinkError,
}

impl Peer for Stale {
    fn call(
        &self,
        node: &str,
        _action: &'static str,
        _frame: &StateFrame,
        _timeout: Duration,
    ) -> Result<Vec<u8>, LinkError> {
        let mut asked = self.asked.lock().unwrap();
        asked.push(node.to_owned());
        let times = asked.iter().filter(|n| *n == node).count();
        let reply = match node {
            "a" => return Err(self.fails),
            "c" if times >= 2 => Reply::Value(None),
            _ => Reply::NotLeader(Some(1)),
        };
        let mut body = Vec::new();
        oss_state::wire::encode_reply(&reply, &mut body);
        let mut out = Vec::new();
        StateFrame {
            body,
            ..StateFrame::default()
        }
        .write(&mut oss_transport::stream::Output::new(&mut out, 1 << 20))
        .expect("frame");
        Ok(out)
    }
}

#[test]
fn a_hint_naming_a_member_this_call_could_not_reach_is_not_followed() {
    // Refused, or turned away busy (its groups stopped, the process up).
    for fails in [LinkError::Unreachable, LinkError::Busy] {
        let nodes = Arc::new(Stale {
            asked: Mutex::new(Vec::new()),
            fails,
        });
        let c = Group::new(
            GROUP,
            vec![(1, "a".into()), (2, "b".into()), (3, "c".into())],
            Arc::clone(&nodes) as Arc<dyn Peer>,
            ClientSettings {
                backoff: Duration::from_millis(1),
                ..ClientSettings::default()
            },
        );
        assert_eq!(get(&c), Some(Reply::Value(None)), "{fails:?}");
        let asked = nodes.asked.lock().unwrap().clone();
        // The dead one is asked again only when its turn comes round.
        let dead = asked.iter().filter(|n| *n == "a").count();
        assert!(dead <= 2, "{fails:?} {asked:?}");
    }
}

#[test]
fn a_member_that_took_a_whole_attempt_to_fail_is_passed_over_in_turn() {
    let nodes = Arc::new(Stale {
        asked: Mutex::new(Vec::new()),
        fails: LinkError::Lost,
    });
    let c = Group::new(
        GROUP,
        vec![(1, "a".into()), (2, "b".into()), (3, "c".into())],
        Arc::clone(&nodes) as Arc<dyn Peer>,
        ClientSettings {
            backoff: Duration::from_millis(1),
            ..ClientSettings::default()
        },
    );
    assert_eq!(get(&c), Some(Reply::Value(None)));
    let asked = nodes.asked.lock().unwrap().clone();
    assert_eq!(asked.iter().filter(|n| *n == "a").count(), 1, "{asked:?}");
}
