//! The applied state as the REST front reads it. Once the member stops
//! following the manager its applied state names, it answers that state
//! with the manager cleared and the no-manager block added, as Java's
//! `Coordinator.becomeCandidate` applies it, until it applies a state from
//! the manager it follows now: a Java node keeps the no-manager state while
//! it joins a new manager, until that manager's first state is committed.

use std::sync::Arc;
use std::time::Instant;

use oss_stock_cluster_state::ClusterState;

use super::super::committed::Committed;
use super::super::no_manager::without_manager;

/// One look at the applied state.
pub(crate) struct Seen {
    /// The state to answer from, if one was applied.
    pub(crate) state: Option<Arc<ClusterState>>,
    /// The slot's change count when seen.
    pub(crate) seq: u64,
}

/// The state now.
pub(crate) fn now(committed: &Committed) -> Seen {
    look(committed, u64::MAX, Instant::now())
}

/// The state once the slot changed after `seq`, or as it is at `deadline`.
pub(crate) fn changed(committed: &Committed, seq: u64, deadline: Instant) -> Seen {
    look(committed, seq, deadline)
}

fn look(committed: &Committed, seq: u64, deadline: Instant) -> Seen {
    let seen = committed.wait_change(seq, deadline);
    let state = seen.state.map(|state| {
        if state.nodes.cluster_manager.as_deref() == seen.leader.as_deref() {
            state
        } else {
            without_manager(&state).map_or(state, Arc::new)
        }
    });
    Seen {
        state,
        seq: seen.changes,
    }
}

/// Applies `state` and follows the manager it names, as the coordination
/// thread does.
#[cfg(test)]
pub(crate) fn publish(committed: &Committed, state: ClusterState) {
    let leader = state.nodes.cluster_manager.clone();
    committed.applied(Arc::new(state));
    committed.following(leader);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use super::super::super::committed::Committed;
    use super::super::health::compute::tests::recorded;

    #[test]
    fn a_member_without_a_manager_answers_the_state_without_one() {
        let committed = Committed::default();
        assert!(super::now(&committed).state.is_none());
        committed.applied(Arc::new(recorded(49)));
        let lost = super::now(&committed).state.expect("state");
        assert!(lost.nodes.cluster_manager.is_none());
        assert!(lost.blocks.global.as_slice().iter().any(|b| b.id == 2));
        committed.following(Some("manager".to_owned()));
        // A new manager followed before its first state is applied.
        let joining = super::now(&committed).state.expect("state");
        assert!(joining.nodes.cluster_manager.is_none());
        committed.following(recorded(49).nodes.cluster_manager);
        let back = super::now(&committed).state.expect("state");
        assert_eq!(
            back.nodes.cluster_manager,
            recorded(49).nodes.cluster_manager
        );
    }

    #[test]
    fn a_wait_ends_at_a_change_of_manager() {
        let committed = Arc::new(Committed::default());
        super::publish(&committed, recorded(49));
        let seq = super::now(&committed).seq;
        let other = Arc::clone(&committed);
        let waiter = std::thread::spawn(move || {
            super::changed(&other, seq, Instant::now() + Duration::from_secs(30))
        });
        committed.following(None);
        let seen = waiter.join().expect("waiter");
        assert_ne!(seen.seq, seq);
        assert!(seen.state.expect("state").nodes.cluster_manager.is_none());
    }
}
