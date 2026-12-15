//! The wanted members of group 1 from the platform's list of nodes
//! (Kubernetes): the pods of the state StatefulSet, named `<prefix><ordinal>`
//! with the voter id the ordinal plus one. Only adds: a pod leaving the list
//! removes nobody (a restarting pod leaves it too), so scale-down and the
//! replacement of a dead node stay the operator's `PUT`. The leader writes
//! the result into the `members/desired` register, so the register stays the
//! one replicated truth, and only after the same additions have been listed
//! for a whole window.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_state::NodeId;
use oss_state::members::{MAX_VOTERS, Members};

/// The platform's names for the state nodes.
pub type View = Arc<dyn Fn() -> Option<Vec<String>> + Send + Sync>;

/// How the platform source decides.
#[derive(Clone)]
pub struct Platform {
    /// The voters group 1 grows to, at most.
    pub voters: usize,
    /// The pods' name up to the ordinal, `state-` for `state-0`.
    pub prefix: String,
    /// The voter id of the pod with ordinal 0 (1 on a StatefulSet).
    pub first_id: NodeId,
    /// How long the same additions must be listed before they are written.
    pub stable: Duration,
    /// The platform's list of node names.
    pub view: View,
}

impl std::fmt::Debug for Platform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Platform")
            .field("voters", &self.voters)
            .field("prefix", &self.prefix)
            .field("first_id", &self.first_id)
            .field("stable", &self.stable)
            .finish_non_exhaustive()
    }
}

/// The voter id of the pod `name` (`<prefix><ordinal>`: the ordinal plus
/// `first_id`).
#[must_use]
pub fn id_of(p: &Platform, name: &str) -> Option<NodeId> {
    let ordinal: NodeId = name.strip_prefix(p.prefix.as_str())?.parse().ok()?;
    ordinal.checked_add(p.first_id)
}

/// The name of voter `id`.
#[must_use]
pub fn name_of(p: &Platform, id: NodeId) -> Option<String> {
    Some(format!("{}{}", p.prefix, id.checked_sub(p.first_id)?))
}

/// The voters to add to `group` from the platform's `names`: ids never held,
/// lowest first, up to `voters` in all. Nothing unless a majority of the
/// group's voters is on the list (a list that lacks them is a sick list), and
/// nothing at all for an empty one.
#[must_use]
pub fn additions(p: &Platform, names: &[String], group: &Members) -> Vec<NodeId> {
    let present: std::collections::BTreeSet<NodeId> =
        names.iter().filter_map(|n| id_of(p, n)).collect();
    let here = group.voters.iter().filter(|i| present.contains(i)).count();
    if present.is_empty() || here.saturating_mul(2) <= group.voters.len() {
        return Vec::new();
    }
    let room = p
        .voters
        .min(MAX_VOTERS)
        .saturating_sub(group.voters.len().saturating_add(group.learners.len()));
    present
        .into_iter()
        .filter(|i| !group.ever.contains(i))
        .take(room)
        .collect()
}

/// Remembers which additions are listed and since when.
#[derive(Default)]
pub struct Stable {
    seen: Option<(Vec<NodeId>, Instant)>,
}

impl Stable {
    /// The additions once `adds` have been the same for `window`; empty
    /// until then (and resets on any change).
    pub fn settled(&mut self, adds: Vec<NodeId>, window: Duration) -> Vec<NodeId> {
        if adds.is_empty() {
            self.seen = None;
            return adds;
        }
        match &self.seen {
            Some((was, since)) if *was == adds => {
                if since.elapsed() >= window {
                    return adds;
                }
            }
            _ => self.seen = Some((adds, Instant::now())),
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(voters: usize) -> Platform {
        Platform {
            voters,
            prefix: "state-".to_owned(),
            first_id: 1,
            stable: Duration::from_millis(20),
            view: Arc::new(|| None),
        }
    }

    fn names(ords: &[u64]) -> Vec<String> {
        ords.iter().map(|o| format!("state-{o}")).collect()
    }

    #[test]
    fn a_pod_is_its_ordinal_plus_one_and_other_names_are_ignored() {
        let p = p(3);
        assert_eq!(id_of(&p, "state-0"), Some(1));
        assert_eq!(id_of(&p, "state-12"), Some(13));
        assert_eq!(id_of(&p, "other-1"), None);
        assert_eq!(id_of(&p, "state-x"), None);
        assert_eq!(name_of(&p, 3), Some("state-2".to_owned()));
        assert_eq!(name_of(&p, 0), None);
    }

    #[test]
    fn scaling_up_adds_the_lowest_unused_pods_up_to_the_target() {
        let group = Members::bootstrap(&[1]);
        assert_eq!(additions(&p(3), &names(&[0, 1, 2, 3]), &group), vec![2, 3]);
        // The target caps it, learners count toward it.
        assert_eq!(additions(&p(2), &names(&[0, 1, 2, 3]), &group), vec![2]);
    }

    #[test]
    fn nothing_is_added_on_an_empty_list_or_one_missing_most_voters() {
        let group = Members::bootstrap(&[1, 2, 3]);
        assert!(additions(&p(5), &[], &group).is_empty());
        // Only voter 1's pod is listed: a sick list.
        assert!(additions(&p(5), &names(&[0, 4, 5]), &group).is_empty());
        // Two of three listed: fine.
        assert_eq!(additions(&p(5), &names(&[0, 1, 4]), &group), vec![5]);
    }

    #[test]
    fn an_id_the_group_once_held_is_never_added_again_and_nothing_is_removed() {
        let mut group = Members::bootstrap(&[1, 2, 3]);
        group
            .apply(&oss_state::members::MemberOp::Remove { id: 3 })
            .expect("remove");
        // Pod 2 (id 3) is back on the list: its id was removed, so no.
        assert!(additions(&p(3), &names(&[0, 1, 2]), &group).is_empty());
        // And a pod missing from the list changes nothing here: only adds.
        assert!(additions(&p(3), &names(&[0, 1]), &group).is_empty());
    }

    #[test]
    fn additions_are_written_only_once_they_have_held_for_the_window() {
        let mut s = Stable::default();
        assert!(s.settled(vec![4], Duration::from_millis(20)).is_empty());
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(s.settled(vec![4], Duration::from_millis(20)), vec![4]);
        // A change restarts the window; an empty answer resets.
        assert!(s.settled(vec![4, 5], Duration::from_millis(20)).is_empty());
        assert!(s.settled(Vec::new(), Duration::from_millis(20)).is_empty());
        assert!(s.settled(vec![4], Duration::from_millis(20)).is_empty());
    }
}
