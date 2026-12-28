//! docs/specs/metadata-on-state/SPEC.md AC-31: back from an outage of the
//! lease store, a node with the grace on revokes no other node's lease for
//! one lifetime after its own renewal lands again, so the others renew
//! first; with the grace off (the default) it revokes at once, as before.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oss_blob::state::{MemState, StateStore};
use oss_blob::{BlobError, BlobResult, ListPage, RegisterRead, SwapOutcome};
use oss_cluster::lease::DeadOutcome;

use crate::leases::{Fleet, TTL, lease};

/// Two nodes join, then the store answers no one for two lifetimes, and
/// `n1` renews first when it comes back. What `n1` may do to `n2`'s lease.
fn back_from_an_outage(grace: bool) -> (bool, DeadOutcome, bool) {
    let fleet = Fleet::new();
    let (n1, n2) = (fleet.node(), fleet.node());
    n1.set_outage_grace(grace);
    n1.renew(&lease("n1")).unwrap();
    n2.renew(&lease("n2")).unwrap();
    // ARITH: test times.
    fleet.clock.advance(2 * TTL);
    n1.renew(&lease("n1")).unwrap();
    let taken = n1.revoke("n2", None);
    let judged = n1.revoke_dead("n2", "en2");
    // ARITH: test times. Still withheld just before a lifetime has passed.
    fleet.clock.advance(TTL - 1);
    let taken = taken || n1.revoke("n2", None);
    // One lifetime after its return, a node still silent is taken.
    fleet.clock.advance(1);
    let later = n1.revoke("n2", None);
    (taken, judged, later)
}

#[test]
fn back_from_an_outage_a_node_gives_the_others_a_lifetime_to_renew() {
    assert_eq!(
        back_from_an_outage(true),
        (false, DeadOutcome::Withheld, true)
    );
    let (taken, _, _) = back_from_an_outage(false);
    assert!(
        taken,
        "with the grace off the expired lease is taken at once"
    );
}

#[test]
fn a_node_that_renews_in_time_waits_only_after_its_first_renewal() {
    let fleet = Fleet::new();
    let (n1, n2) = (fleet.node(), fleet.node());
    n1.set_outage_grace(true);
    n2.renew(&lease("n2")).unwrap();
    n1.renew(&lease("n1")).unwrap();
    assert!(
        n1.in_outage_grace(fleet.clock.now()),
        "after its first renewal"
    );
    // n1 renews every third of a lifetime; n2 falls silent.
    for _ in 0..4 {
        // ARITH: test times.
        fleet.clock.advance(TTL / 3);
        n1.renew(&lease("n1")).unwrap();
    }
    assert!(!n1.in_outage_grace(fleet.clock.now()));
    assert!(n1.revoke("n2", None), "an expired lease is taken");
}

/// A store whose members index stops answering when `failing` is set: a
/// lease write lands, the enrolment after it fails.
struct IndexDown {
    inner: MemState,
    failing: AtomicBool,
}

impl IndexDown {
    fn check(&self, key: &str) -> BlobResult<()> {
        if self.failing.load(Ordering::Relaxed) && key.ends_with("/members") {
            return Err(BlobError::Unavailable);
        }
        Ok(())
    }
}

impl StateStore for IndexDown {
    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.check(key)?;
        self.inner.read(key, buf)
    }

    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.check(key)?;
        self.inner.swap(key, expected, value)
    }

    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.check(key)?;
        self.inner.create(key, value)
    }

    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.inner.delete(key, expected)
    }

    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        // LIST: a test double's pass-through.
        self.inner.list(prefix, start_after, max_keys, visit)
    }
}

#[test]
fn a_renewal_that_lands_before_its_enrolment_fails_starts_the_grace() {
    let fleet = Fleet::new();
    let store = Arc::new(IndexDown {
        inner: MemState::new(1 << 20),
        failing: AtomicBool::new(true),
    });
    let n1 = fleet
        .node()
        .with_state(Arc::clone(&store) as Arc<dyn StateStore>);
    n1.set_outage_grace(true);
    assert!(n1.renew(&lease("n1")).is_err(), "the enrolment failed");
    assert!(n1.in_outage_grace(fleet.clock.now()), "the lease landed");
}
