//! A data group's client over the pool: a hint naming a pool node reaches
//! it, the answering member is kept by id, and a heard member that cannot
//! be reached is asked first no more.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_state::command::Query;
use oss_state::store::Exchange;
use oss_state::wire::Request;
use oss_state::{NodeId, Reply};
use oss_transport::actions::state::StateFrame;

use super::super::link::{LinkError, Peer, Unreached};
use super::super::places::Places;
use super::super::pool::{parse, target};
use super::{ClientSettings, Group, NOT_LEADER_PAUSE};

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
    // The ask of `c` it first answers as leader.
    ready: usize,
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
            "c" if times >= self.ready => Reply::Value(None),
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
            ready: 2,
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
        ready: 2,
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

// Every node is down: group 1 never answers.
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
fn a_first_call_while_group_one_does_not_answer_still_reaches_its_group() {
    let slow = ClientSettings {
        deadline: Duration::from_secs(1),
        backoff: Duration::from_millis(100),
        ..ClientSettings::default()
    };
    let root = Group::new(1, vec![(1, "r".into())], Arc::new(Down), slow.clone());
    let nodes = Arc::new(Nodes {
        leader: "b".into(),
        dead: Mutex::new(Vec::new()),
        asked: Mutex::new(Vec::new()),
        hint: 1,
    });
    let c = Group::new(
        GROUP,
        vec![(2, "b".into())],
        Arc::clone(&nodes) as Arc<dyn Peer>,
        slow,
    )
    .with_places(Arc::new(Places::new(root)));
    // Group 1 is given half the call; the group itself answers in the rest.
    assert_eq!(get(&c), Some(Reply::Value(None)));
}

// One member that answers `NotLeader` with no hint until asked `times`
// times, as a group electing does.
struct Electing {
    asked: Mutex<usize>,
    times: usize,
}

impl Peer for Electing {
    fn call(
        &self,
        _node: &str,
        _action: &'static str,
        _frame: &StateFrame,
        _timeout: Duration,
    ) -> Result<Vec<u8>, LinkError> {
        let mut asked = self.asked.lock().unwrap();
        *asked = asked.saturating_add(1);
        let reply = if *asked > self.times {
            Reply::Value(None)
        } else {
            Reply::NotLeader(None)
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
fn pauses_after_not_leader_stay_short_so_a_new_leader_is_found_soon() {
    let c = Group::new(
        GROUP,
        vec![(1, "a".into())],
        Arc::new(Electing {
            asked: Mutex::new(0),
            times: 8,
        }),
        ClientSettings::default(),
    );
    let started = std::time::Instant::now();
    assert_eq!(get(&c), Some(Reply::Value(None)));
    // Doubling from 20 ms sleeps about 3 s before the ninth ask; capped,
    // about 1 s.
    assert!(
        started.elapsed() < Duration::from_millis(2_200),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_group_still_electing_is_asked_until_the_deadline_not_a_hop_count() {
    // 20 refusals take about 3 s at the capped pause: more than the 12
    // hops a call may make, less than its 5 s deadline.
    let c = Group::new(
        GROUP,
        vec![(1, "a".into())],
        Arc::new(Electing {
            asked: Mutex::new(0),
            times: 20,
        }),
        ClientSettings::default(),
    );
    assert_eq!(get(&c), Some(Reply::Value(None)));
}

// As `Stale`, `a` failing only after a quarter of an attempt.
struct SlowStale(Stale);

impl Peer for SlowStale {
    fn call(
        &self,
        node: &str,
        action: &'static str,
        frame: &StateFrame,
        timeout: Duration,
    ) -> Result<Vec<u8>, LinkError> {
        if node == "a" {
            std::thread::sleep(timeout.checked_div(2).unwrap_or_default());
        }
        self.0.call(node, action, frame, timeout)
    }
}

#[test]
fn a_member_busy_or_unreachable_only_after_a_long_wait_is_passed_over_in_turn() {
    // Calls queued behind a socket to a silent host still opening come
    // back busy at the end of the attempt.
    for fails in [LinkError::Unreachable, LinkError::Busy] {
        let nodes = Arc::new(SlowStale(Stale {
            asked: Mutex::new(Vec::new()),
            fails,
            ready: 2,
        }));
        let c = Group::new(
            GROUP,
            vec![(1, "a".into()), (2, "b".into()), (3, "c".into())],
            Arc::clone(&nodes) as Arc<dyn Peer>,
            ClientSettings {
                attempt: Duration::from_millis(40),
                backoff: Duration::from_millis(1),
                ..ClientSettings::default()
            },
        );
        assert_eq!(get(&c), Some(Reply::Value(None)), "{fails:?}");
        let asked = nodes.0.asked.lock().unwrap().clone();
        assert_eq!(
            asked.iter().filter(|n| *n == "a").count(),
            1,
            "{fails:?} {asked:?}"
        );
    }
}

// As `Stale`, keeping what each call said it could not reach.
struct Hinted(Stale, Mutex<Vec<(String, Vec<NodeId>, u32)>>);

impl Peer for Hinted {
    fn call(
        &self,
        node: &str,
        action: &'static str,
        frame: &StateFrame,
        timeout: Duration,
    ) -> Result<Vec<u8>, LinkError> {
        self.call_hinted(node, action, frame, timeout, Unreached::default())
    }

    fn call_hinted(
        &self,
        node: &str,
        action: &'static str,
        frame: &StateFrame,
        timeout: Duration,
        unreached: Unreached<'_>,
    ) -> Result<Vec<u8>, LinkError> {
        self.1
            .lock()
            .unwrap()
            .push((node.to_owned(), unreached.ids.to_vec(), unreached.place));
        self.0.call(node, action, frame, timeout)
    }
}

#[test]
fn a_call_tells_the_next_member_which_it_could_not_reach() {
    let nodes = Arc::new(Hinted(
        Stale {
            asked: Mutex::new(Vec::new()),
            fails: LinkError::Unreachable,
            ready: 2,
        },
        Mutex::new(Vec::new()),
    ));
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
    let calls = nodes.1.lock().unwrap().clone();
    assert_eq!(calls[0], ("a".to_owned(), Vec::new(), 0), "{calls:?}");
    assert!(
        calls[1..].iter().all(|(_, u, _)| u == &vec![1]),
        "{calls:?}"
    );
    // Each member keeps the place it was first told at.
    let place = |n: &str| calls[1..].iter().find(|c| c.0 == n).map(|c| c.2);
    assert_eq!((place("b"), place("c")), (Some(0), Some(1)), "{calls:?}");
    for (n, _, p) in &calls[1..] {
        assert_eq!(Some(*p), place(n), "{calls:?}");
    }
}

// As `Stale`, keeping when each ask was made.
struct Timed(Stale, Mutex<Vec<Instant>>);

impl Peer for Timed {
    fn call(
        &self,
        node: &str,
        action: &'static str,
        frame: &StateFrame,
        timeout: Duration,
    ) -> Result<Vec<u8>, LinkError> {
        self.1.lock().unwrap().push(Instant::now());
        self.0.call(node, action, frame, timeout)
    }
}

#[test]
fn while_the_others_elect_a_dead_member_asked_again_costs_no_longer_pause() {
    let nodes = Arc::new(Timed(
        Stale {
            asked: Mutex::new(Vec::new()),
            fails: LinkError::Unreachable,
            ready: 5,
        },
        Mutex::new(Vec::new()),
    ));
    let c = Group::new(
        GROUP,
        vec![(1, "a".into()), (2, "b".into()), (3, "c".into())],
        Arc::clone(&nodes) as Arc<dyn Peer>,
        ClientSettings::default(),
    );
    assert_eq!(get(&c), Some(Reply::Value(None)));
    let at = nodes.1.lock().unwrap().clone();
    let asked = nodes.0.asked.lock().unwrap().clone();
    // Once a member answered, no pause is longer than after `NotLeader`.
    let most = NOT_LEADER_PAUSE + Duration::from_millis(100);
    for (i, w) in at.windows(2).enumerate().skip(1) {
        let gap = w[1].duration_since(w[0]);
        assert!(gap <= most, "{gap:?} before ask {} of {asked:?}", i + 1);
    }
}
