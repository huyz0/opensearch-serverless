//! The members clients ask, learned from the group itself. A client starts
//! from the node's configured list (`serverless.state.voters`) and, when
//! calls fail or a hint names a member it does not know, reads the current
//! configuration of the root group and keeps it: members added since the
//! node started become reachable, removed ones are no longer tried. The
//! configured list stays as a fallback, so a bad answer or an empty one
//! never leaves a client without a member to ask.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_state::command::Query;
use oss_state::members::Members;
use oss_state::wire::{Request, decode_reply, encode_request};
use oss_state::{NodeId, Reply};
use oss_transport::actions::state::{CALL_ACTION, StateFrame};

use super::link::{Peer, body_of};

/// The group whose configuration the others follow.
const ROOT: u64 = 1;
/// The least time between two reads of the configuration.
const EVERY: Duration = Duration::from_secs(3);

#[derive(Default)]
struct Learned {
    list: Vec<(NodeId, String)>,
    removed: BTreeSet<NodeId>,
}

/// The member list of the state groups on this node, shared by its clients.
pub struct Roster {
    seed: Vec<(NodeId, String)>,
    learned: Mutex<Learned>,
    last: Mutex<Option<Instant>>,
}

impl Roster {
    /// A roster starting from `seed` (`(voter id, node id)`).
    #[must_use]
    pub fn new(seed: Vec<(NodeId, String)>) -> Arc<Self> {
        Arc::new(Self {
            seed,
            learned: Mutex::new(Learned::default()),
            last: Mutex::new(None),
        })
    }

    /// The members to ask, learned ones first, then the configured ones the
    /// group did not remove.
    #[must_use]
    pub fn members(&self) -> Vec<(NodeId, String)> {
        let learned = self.learned.lock().unwrap_or_else(PoisonError::into_inner);
        let mut all = learned.list.clone();
        for (id, node) in &self.seed {
            if !learned.removed.contains(id) && !all.iter().any(|(i, _)| i == id) {
                all.push((*id, node.clone()));
            }
        }
        all
    }

    /// Whether `id` is a member this roster would ask.
    #[must_use]
    pub fn knows(&self, id: NodeId) -> bool {
        self.members().iter().any(|(i, _)| *i == id)
    }

    /// Keeps `members` as what the group says: its voters and learners,
    /// named from the group's own names, else the configured ones. A member
    /// with no name anywhere is left out; an answer with no voters is not
    /// believed. Returns whether it was taken.
    pub fn adopt(&self, members: &Members) -> bool {
        if members.voters.is_empty() {
            return false;
        }
        // Voters first: a learner never leads, so it is asked last.
        let list: Vec<(NodeId, String)> = members
            .voters
            .iter()
            .chain(members.learners.iter())
            .filter_map(|id| {
                let name = members.names.get(id).cloned().or_else(|| {
                    self.seed
                        .iter()
                        .find(|(i, _)| i == id)
                        .map(|(_, n)| n.clone())
                })?;
                Some((*id, name))
            })
            .collect();
        if list.is_empty() {
            return false;
        }
        *self.learned.lock().unwrap_or_else(PoisonError::into_inner) = Learned {
            list,
            removed: members.removed.clone(),
        };
        true
    }

    /// Reads the root group's configuration from the first member that
    /// answers it as a settled one (a read the leader confirms), at most
    /// once in a few seconds. Returns whether a configuration was taken.
    pub fn refresh(&self, peer: &dyn Peer, attempt: Duration, deadline: Instant) -> bool {
        {
            let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
            if last.is_some_and(|t| t.elapsed() < EVERY) {
                return false;
            }
            *last = Some(Instant::now());
        }
        let mut body = Vec::new();
        encode_request(&Request::Query(Query::Members), &mut body);
        let frame = StateFrame {
            group: ROOT,
            body,
            ..StateFrame::default()
        };
        for (_, node) in self.members() {
            // No longer than the call that asked has left.
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let Ok(answer) = peer.call(&node, CALL_ACTION, &frame, attempt.min(left)) else {
                continue;
            };
            let reply = body_of(&answer).and_then(|b| decode_reply(&b));
            if let Some(Reply::Members(bytes)) = reply
                && let Some((0, rest)) = bytes.split_first()
                && let Some(members) = Members::decode(rest)
                && self.adopt(&members)
            {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn far() -> Instant {
        Instant::now().checked_add(Duration::from_secs(5)).unwrap()
    }

    fn seed() -> Vec<(NodeId, String)> {
        vec![(1, "a".into()), (2, "b".into()), (3, "c".into())]
    }

    #[test]
    fn the_group_adds_and_removes_members_and_the_seed_stays_a_fallback() {
        let r = Roster::new(seed());
        assert_eq!(r.members().len(), 3);
        let mut m = Members::bootstrap(&[1, 2, 3]);
        m.apply(&oss_state::members::MemberOp::AddLearner {
            id: 4,
            node: "d".into(),
        })
        .expect("add");
        assert!(r.adopt(&m));
        let ids: Vec<NodeId> = r.members().iter().map(|(i, _)| *i).collect();
        assert_eq!(ids, vec![1, 2, 3, 4]);
        // 3 leaves: gone from the list although configured.
        m.apply(&oss_state::members::MemberOp::Remove { id: 3 })
            .expect("remove");
        assert!(r.adopt(&m));
        let ids: Vec<NodeId> = r.members().iter().map(|(i, _)| *i).collect();
        assert_eq!(ids, vec![1, 2, 4]);
        assert!(r.knows(4) && !r.knows(3));
    }

    #[test]
    fn an_answer_with_no_voters_or_no_names_is_not_believed() {
        let r = Roster::new(seed());
        assert!(!r.adopt(&Members::default()));
        // Voter 9 has no name anywhere: left out, and nothing else is left.
        let m = Members::bootstrap(&[9]);
        assert!(!r.adopt(&m));
        assert_eq!(r.members().len(), 3);
    }

    // Answers `Members` with `reply` from every node but `dead`.
    struct Fake {
        dead: &'static str,
        reply: Reply,
        asked: Mutex<Vec<String>>,
    }

    impl Peer for Fake {
        fn call(
            &self,
            node: &str,
            _action: &'static str,
            _frame: &StateFrame,
            _timeout: Duration,
        ) -> Result<Vec<u8>, super::super::link::LinkError> {
            self.asked.lock().unwrap().push(node.to_owned());
            if node == self.dead {
                return Err(super::super::link::LinkError::Unreachable);
            }
            let mut body = Vec::new();
            oss_state::wire::encode_reply(&self.reply, &mut body);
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
    fn a_refresh_asks_past_a_dead_member_and_is_rate_limited() {
        let mut m = Members::bootstrap(&[1, 2, 3]);
        m.apply(&oss_state::members::MemberOp::AddLearner {
            id: 4,
            node: "d".into(),
        })
        .expect("add");
        let mut bytes = vec![0];
        bytes.extend(m.encode());
        let fake = Fake {
            dead: "a",
            reply: Reply::Members(bytes),
            asked: Mutex::new(Vec::new()),
        };
        let r = Roster::new(seed());
        assert!(r.refresh(&fake, Duration::from_millis(50), far()));
        assert_eq!(*fake.asked.lock().unwrap(), vec!["a", "b"]);
        assert!(r.knows(4));
        // Too soon for another read.
        assert!(!r.refresh(&fake, Duration::from_millis(50), far()));
        assert_eq!(fake.asked.lock().unwrap().len(), 2);
    }

    // A cluster of nodes a..d: group 1 answers `Members` from whoever is
    // `lead`; any other group answers NotLeader(4) from a..c and a plain
    // reply from d. Records every node called.
    struct Scripted {
        members: Vec<u8>,
        alive: Vec<&'static str>,
        asked: Mutex<Vec<(String, u64)>>,
    }

    impl Peer for Scripted {
        fn call(
            &self,
            node: &str,
            _action: &'static str,
            frame: &StateFrame,
            _timeout: Duration,
        ) -> Result<Vec<u8>, super::super::link::LinkError> {
            self.asked
                .lock()
                .unwrap()
                .push((node.to_owned(), frame.group));
            if !self.alive.contains(&node) {
                return Err(super::super::link::LinkError::Unreachable);
            }
            let reply = if frame.group == 1 {
                Reply::Members(self.members.clone())
            } else if node == "d" {
                Reply::Members(Vec::new())
            } else {
                Reply::NotLeader(Some(4))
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

    fn scripted(alive: Vec<&'static str>, m: &Members) -> Arc<Scripted> {
        let mut members = vec![0];
        members.extend(m.encode());
        Arc::new(Scripted {
            members,
            alive,
            asked: Mutex::new(Vec::new()),
        })
    }

    fn client(peer: &Arc<Scripted>, roster: Arc<Roster>) -> super::super::client::Group {
        let settings = super::super::client::ClientSettings {
            backoff: Duration::from_millis(1),
            ..super::super::client::ClientSettings::default()
        };
        super::super::client::Group::learning(
            7,
            roster,
            Arc::clone(peer) as Arc<dyn Peer>,
            settings,
        )
    }

    fn ask(c: &super::super::client::Group) -> Option<Reply> {
        use oss_state::store::Exchange;
        c.exchange(&Request::Query(Query::Range))
    }

    #[test]
    fn a_hint_naming_a_member_added_since_boot_reaches_it() {
        let mut m = Members::bootstrap(&[1, 2, 3]);
        m.apply(&oss_state::members::MemberOp::AddLearner {
            id: 4,
            node: "d".into(),
        })
        .expect("add");
        let peer = scripted(vec!["a", "b", "c", "d"], &m);
        let c = client(&peer, Roster::new(seed()));
        assert_eq!(ask(&c), Some(Reply::Members(Vec::new())));
        let asked = peer.asked.lock().unwrap().clone();
        // The hint named 4, unknown: group 1 was read, then 4 asked.
        assert!(asked.contains(&("a".into(), 1)), "{asked:?}");
        assert_eq!(asked.last(), Some(&("d".into(), 7)));
    }

    #[test]
    fn when_every_listed_member_failed_the_list_is_read_again() {
        let mut m = Members::bootstrap(&[1, 2, 3]);
        m.apply(&oss_state::members::MemberOp::AddLearner {
            id: 4,
            node: "d".into(),
        })
        .expect("add");
        m.apply(&oss_state::members::MemberOp::Remove { id: 1 })
            .expect("remove");
        m.apply(&oss_state::members::MemberOp::Remove { id: 2 })
            .expect("remove");
        // Only the member a roster seeded with `b` can reach is `c`.
        let peer = scripted(vec!["c", "d"], &m);
        let roster = Roster::new(vec![(1, "a".into()), (2, "b".into()), (3, "c".into())]);
        let c = client(&peer, roster);
        assert_eq!(ask(&c), Some(Reply::Members(Vec::new())));
        let asked = peer.asked.lock().unwrap().clone();
        // The removed members are not asked again after the list was read.
        let after = asked
            .iter()
            .position(|(n, g)| n == "c" && *g == 1)
            .expect("read");
        assert!(
            asked[after..].iter().all(|(n, _)| n != "a" && n != "b"),
            "{asked:?}"
        );
    }

    #[test]
    fn a_read_of_the_list_never_runs_past_its_deadline() {
        let m = Members::bootstrap(&[1, 2, 3]);
        let peer = scripted(vec!["a", "b", "c"], &m);
        let r = Roster::new(seed());
        let past = Instant::now();
        std::thread::sleep(Duration::from_millis(2));
        assert!(!r.refresh(peer.as_ref(), Duration::from_secs(1), past));
        assert!(peer.asked.lock().unwrap().is_empty());
    }
}
