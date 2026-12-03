//! Stamping the lease for the anchor (spec `docs/specs/lease-heartbeat`
//! AC-6 to AC-8, AC-10): under `anchor` a node stamps its own lease for 300 s
//! and renews every 100 s, but only while every live lease it holds answers
//! heartbeats. A node it cannot ping (Java, or one that has not read the
//! setting) sends it back to the lease time at the next round, never forward.

use oss_cluster::lease::Membership;
use oss_cluster::lease::heartbeat::Mode;

/// How long the anchor stamps a lease.
pub const ANCHOR_MILLIS: i64 = 300_000;

/// Puts in force the lifetime `mode` allows given the leases `membership`
/// holds; true when the anchor is being stamped. The view is empty before a
/// first refresh, and then nothing is known: the lease time is stamped.
pub fn apply(membership: &Membership, mode: Mode) -> bool {
    // A node says it answers heartbeats whenever its own mode is not `off`
    // (a node that has not read the setting is `off`).
    membership.set_heartbeat_advertised(mode != Mode::Off);
    if mode == Mode::Off && membership.stamp_lifetime_millis() == membership.ttl_millis() {
        return false; // The common case: nothing more to look at.
    }
    let live: Vec<_> = membership
        .current()
        .iter()
        .filter(|l| !l.revoked)
        .cloned() // ALLOC: one lease a live node, at most max_members.
        .collect(); // ALLOC: as above.
    let anchored = !live.is_empty() && mode.effective(&live) == Mode::Anchor;
    membership.set_stamp_lifetime(anchored.then_some(ANCHOR_MILLIS));
    anchored
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_blob::{BlobStore, Emulator};
    use oss_cluster::lease::heartbeat::HEARTBEAT_ROLE;
    use oss_cluster::lease::{LeaseConfig, SystemClock};
    use oss_format::NodeLease;
    use std::sync::Arc;

    fn node(id: &str, handler: bool) -> NodeLease {
        let mut l = NodeLease::new(id, "e", "127.0.0.1:9300", 0);
        if handler {
            l.set_roles(vec![HEARTBEAT_ROLE.to_owned()]);
        }
        l
    }

    fn make(store: &Arc<dyn BlobStore>) -> Membership {
        Membership::new(
            Arc::clone(store),
            "d/",
            Arc::new(SystemClock),
            LeaseConfig {
                ttl_millis: 60_000,
                max_members: 8,
                conditional_deletes: false,
            },
        )
        .expect("membership")
    }

    /// One membership over a store holding `others`, itself enrolled as a handler.
    fn fleet(others: &[(&str, bool)]) -> Membership {
        fleet_on(
            &(Arc::new(Emulator::new(1 << 20, 1)) as Arc<dyn BlobStore>),
            others,
        )
    }

    fn fleet_on(store: &Arc<dyn BlobStore>, others: &[(&str, bool)]) -> Membership {
        let make_old = || {
            Membership::new(
                Arc::clone(store),
                "d/",
                Arc::new(SystemClock),
                LeaseConfig {
                    ttl_millis: 60_000,
                    max_members: 8,
                    conditional_deletes: false,
                },
            )
            .expect("membership")
        };
        for (id, handler) in others {
            make_old().renew(&node(id, *handler)).expect("renew");
        }
        let mine = make(store);
        mine.renew(&node("me", true)).expect("renew");
        mine.refresh().expect("refresh");
        mine
    }

    #[test]
    fn every_live_node_answering_heartbeats_under_anchor_stamps_300_s() {
        let m = fleet(&[("a", true), ("b", true)]);
        assert!(apply(&m, Mode::Anchor));
        assert_eq!(m.stamp_lifetime_millis(), ANCHOR_MILLIS);
    }

    #[test]
    fn verdict_and_off_never_stamp_the_anchor() {
        let m = fleet(&[("a", true)]);
        assert!(!apply(&m, Mode::Verdict));
        assert!(!apply(&m, Mode::Off));
        assert_eq!(m.stamp_lifetime_millis(), 60_000);
    }

    #[test]
    fn a_node_that_answers_no_heartbeat_sends_the_fleet_back_at_once() {
        let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
        let m = fleet_on(&store, &[("a", true)]);
        apply(&m, Mode::Verdict);
        m.take_renewal_request(); // The ask for the handler role.
        assert!(apply(&m, Mode::Anchor));
        assert!(!m.take_renewal_request(), "going longer waits");
        // A node with no handler joins: a Java node, or one with the setting off.
        make(&store).renew(&node("java", false)).expect("renew");
        m.refresh().expect("refresh");
        assert!(
            !apply(&m, Mode::Anchor),
            "a lease without the handler role blocks the anchor"
        );
        assert_eq!(m.stamp_lifetime_millis(), 60_000);
        assert!(
            m.take_renewal_request(),
            "the stamp is cut back at the next tick"
        );
    }

    #[test]
    fn an_empty_view_stamps_the_lease_time() {
        let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
        let m = Membership::new(
            store,
            "d/",
            Arc::new(SystemClock),
            LeaseConfig {
                ttl_millis: 60_000,
                max_members: 8,
                conditional_deletes: false,
            },
        )
        .expect("membership");
        assert!(!apply(&m, Mode::Anchor));
    }

    #[test]
    fn dropping_the_mode_or_a_handlerless_peer_cuts_the_stamp_back_and_asks_for_a_renewal() {
        let m = fleet(&[("a", true)]);
        assert!(apply(&m, Mode::Anchor));
        m.take_renewal_request(); // The ask for the handler role.
        assert!(!apply(&m, Mode::Verdict));
        assert_eq!(m.stamp_lifetime_millis(), 60_000);
        assert!(
            m.take_renewal_request(),
            "rollback re-stamps at the next tick"
        );
    }

    #[test]
    fn a_node_advertises_the_handler_exactly_while_its_own_mode_is_not_off() {
        let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
        let m = make(&store);
        let base = node("me", false);
        let has_role = |m: &Membership| {
            m.own()
                .expect("enrolled")
                .roles()
                .iter()
                .any(|r| r == HEARTBEAT_ROLE)
        };
        m.renew(&base).expect("renew");
        apply(&m, Mode::Verdict);
        assert!(
            m.take_renewal_request(),
            "turned on: peers should see it soon"
        );
        apply(&m, Mode::Verdict);
        assert!(!m.take_renewal_request(), "unchanged asks nothing");
        m.renew(&base).expect("renew");
        assert!(has_role(&m), "the lease says so");
        apply(&m, Mode::Off);
        assert!(m.take_renewal_request(), "turned off");
        m.renew(&base).expect("renew");
        assert!(!has_role(&m));
    }

    #[test]
    fn turning_the_mode_off_while_the_anchor_is_stamped_rolls_the_stamp_back() {
        let m = fleet(&[("a", true)]);
        assert!(apply(&m, Mode::Anchor));
        m.take_renewal_request();
        assert!(!apply(&m, Mode::Off));
        assert_eq!(m.stamp_lifetime_millis(), 60_000);
        assert!(m.take_renewal_request(), "cut back at the next tick");
    }
}
