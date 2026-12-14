//! A group's configuration: who votes, who only learns, and every id the
//! group has ever used (ADR 0905). A configuration is the result of
//! applying the member entries of the log, in order, to a base; applying
//! one entry is deterministic, so every replica reaches the same one.

use std::collections::{BTreeMap, BTreeSet};

use crate::command::NodeId;

/// One change of the configuration, one server at a time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemberOp {
    /// Adds `id`, hosted on `node`, as a learner: it receives the log and
    /// counts nowhere.
    AddLearner {
        /// The new id, never used before.
        id: NodeId,
        /// The node that runs it, as the transport knows it.
        node: String,
    },
    /// Makes the learner `id` a voter.
    Promote {
        /// The learner.
        id: NodeId,
    },
    /// The group's first configuration, the first entry of its log: its
    /// voters. It lets a replica that is sent the log from the start learn
    /// the voters it began with; it applies only to an empty configuration.
    Bootstrap {
        /// The voters.
        voters: Vec<NodeId>,
    },
    /// Removes `id`, a voter or a learner.
    Remove {
        /// The member.
        id: NodeId,
    },
}

/// The most voters a group may have.
pub const MAX_VOTERS: usize = 7;
/// The most members (voters, learners) a group may have at once.
pub const MAX_MEMBERS: usize = 9;
/// The longest node name a configuration entry carries.
pub const MAX_NODE_NAME: usize = 255;

/// The configuration at some point of the log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Members {
    /// Voting members.
    pub voters: BTreeSet<NodeId>,
    /// Non-voting members being caught up.
    pub learners: BTreeSet<NodeId>,
    /// Node names of members added by an entry (bootstrap voters have none).
    pub names: BTreeMap<NodeId, String>,
    /// Every id a configuration has held, removed or not: never reused.
    pub ever: BTreeSet<NodeId>,
    /// Ids removed: messages from them are ignored.
    pub removed: BTreeSet<NodeId>,
}

impl Members {
    /// The bootstrap configuration: these voters.
    #[must_use]
    pub fn bootstrap(voters: &[NodeId]) -> Self {
        Self {
            voters: voters.iter().copied().collect(),
            ever: voters.iter().copied().collect(),
            ..Self::default()
        }
    }

    /// Whether `id` votes or learns.
    #[must_use]
    pub fn contains(&self, id: NodeId) -> bool {
        self.voters.contains(&id) || self.learners.contains(&id)
    }

    /// Applies `op`, or says why it cannot be applied.
    ///
    /// # Errors
    /// The reason, the same on every replica.
    pub fn apply(&mut self, op: &MemberOp) -> Result<(), &'static str> {
        match op {
            MemberOp::Bootstrap { voters } => {
                if !self.ever.is_empty() {
                    return Err("the group is already configured");
                }
                if voters.is_empty() || voters.len() > MAX_VOTERS {
                    return Err("a bootstrap needs one to seven voters");
                }
                self.voters = voters.iter().copied().collect();
                self.ever = self.voters.clone();
            }
            MemberOp::AddLearner { id, node } => {
                if *id == 0 || self.ever.contains(id) {
                    return Err("an id is never reused");
                }
                if node.is_empty() || node.len() > MAX_NODE_NAME {
                    return Err("a member needs a node name");
                }
                if self.voters.len().saturating_add(self.learners.len()) >= MAX_MEMBERS {
                    return Err("the group is full");
                }
                self.learners.insert(*id);
                self.ever.insert(*id);
                self.names.insert(*id, node.clone());
            }
            MemberOp::Promote { id } => {
                if !self.learners.contains(id) {
                    return Err("only a learner is promoted");
                }
                if self.voters.len() >= MAX_VOTERS {
                    return Err("the group has the most voters");
                }
                self.learners.remove(id);
                self.voters.insert(*id);
            }
            MemberOp::Remove { id } => {
                if self.voters.contains(id) {
                    if self.voters.len() <= 1 {
                        return Err("the last voter is not removed");
                    }
                    self.voters.remove(id);
                } else if !self.learners.remove(id) {
                    return Err("not a member");
                }
                self.names.remove(id);
                self.removed.insert(*id);
            }
        }
        Ok(())
    }

    /// The bytes of the configuration, for a snapshot's metadata.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for ids in [&self.voters, &self.learners, &self.ever, &self.removed] {
            out.extend_from_slice(&u32::try_from(ids.len()).unwrap_or(u32::MAX).to_le_bytes());
            for id in ids {
                out.extend_from_slice(&id.to_le_bytes());
            }
        }
        out.extend_from_slice(
            &u32::try_from(self.names.len())
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        for (id, name) in &self.names {
            out.extend_from_slice(&id.to_le_bytes());
            out.extend_from_slice(&u32::try_from(name.len()).unwrap_or(u32::MAX).to_le_bytes());
            out.extend_from_slice(name.as_bytes());
        }
        out
    }

    /// Whether the configuration is one a group can hold: nothing at all
    /// (a replica not yet configured), or voters that are members once
    /// added, never both voter and learner or removed, within the sizes and
    /// with a name only for each member.
    #[must_use]
    pub fn check(&self) -> bool {
        if self.ever.is_empty() {
            return self.voters.is_empty()
                && self.learners.is_empty()
                && self.removed.is_empty()
                && self.names.is_empty();
        }
        let members = self.voters.len().saturating_add(self.learners.len());
        !self.voters.is_empty()
            && self.voters.len() <= MAX_VOTERS
            && members <= MAX_MEMBERS
            && self.voters.is_disjoint(&self.learners)
            && self.voters.is_subset(&self.ever)
            && self.learners.is_subset(&self.ever)
            && self.removed.is_subset(&self.ever)
            && self.removed.is_disjoint(&self.voters)
            && self.removed.is_disjoint(&self.learners)
            && self.names.iter().all(|(id, name)| {
                name.len() <= MAX_NODE_NAME
                    && (self.voters.contains(id) || self.learners.contains(id))
            })
    }

    /// Reads [`Members::encode`]; `None` for anything else, and for a
    /// configuration that is not one ([`Self::check`]).
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut c = crate::opcodec::Cursor(bytes);
        let mut sets: Vec<BTreeSet<NodeId>> = Vec::new();
        for _ in 0..4 {
            let n = usize::try_from(u32::from_le_bytes(c.take(4)?.try_into().ok()?)).ok()?;
            if n > c.0.len() / 8 {
                return None;
            }
            let mut set = BTreeSet::new();
            for _ in 0..n {
                set.insert(c.u64()?);
            }
            sets.push(set);
        }
        let n = usize::try_from(u32::from_le_bytes(c.take(4)?.try_into().ok()?)).ok()?;
        if n > c.0.len() / 12 {
            return None;
        }
        let mut names = BTreeMap::new();
        for _ in 0..n {
            let id = c.u64()?;
            let name = String::from_utf8(c.bytes()?.to_vec()).ok()?;
            names.insert(id, name);
        }
        if !c.0.is_empty() {
            return None;
        }
        let mut sets = sets.into_iter();
        let read = Self {
            voters: sets.next()?,
            learners: sets.next()?,
            ever: sets.next()?,
            removed: sets.next()?,
            names,
        };
        read.check().then_some(read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(id: NodeId) -> MemberOp {
        MemberOp::AddLearner {
            id,
            node: format!("n{id}"),
        }
    }

    #[test]
    fn a_replacement_goes_through_add_promote_remove_and_an_id_is_never_reused() {
        let mut m = Members::bootstrap(&[1, 2, 3]);
        m.apply(&add(4)).unwrap();
        assert_eq!(m.voters.len(), 3);
        m.apply(&MemberOp::Promote { id: 4 }).unwrap();
        assert_eq!(m.voters.len(), 4);
        m.apply(&MemberOp::Remove { id: 1 }).unwrap();
        assert_eq!(m.voters, BTreeSet::from([2, 3, 4]));
        assert!(m.removed.contains(&1));
        assert!(m.apply(&add(1)).is_err());
        assert!(m.apply(&add(4)).is_err());
    }

    #[test]
    fn bad_changes_are_refused_and_change_nothing() {
        let mut m = Members::bootstrap(&[1]);
        let before = m.clone();
        for op in [
            MemberOp::Promote { id: 9 },
            MemberOp::Remove { id: 1 },
            MemberOp::Remove { id: 9 },
            add(0),
            MemberOp::AddLearner {
                id: 5,
                node: String::new(),
            },
        ] {
            assert!(m.apply(&op).is_err(), "{op:?}");
        }
        assert_eq!(m, before);
    }

    #[test]
    fn the_bytes_round_trip_and_nothing_else_decodes() {
        let mut m = Members::bootstrap(&[1, 2, 3]);
        m.apply(&add(4)).unwrap();
        m.apply(&MemberOp::Remove { id: 2 }).unwrap();
        let bytes = m.encode();
        assert_eq!(Members::decode(&bytes), Some(m));
        assert!(Members::decode(&bytes[..bytes.len() - 1]).is_none());
        let mut longer = bytes;
        longer.push(0);
        assert!(Members::decode(&longer).is_none());
        assert!(Members::decode(&[]).is_none());
    }
}
