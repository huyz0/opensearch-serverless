//! A provider names a member the index does not list yet (docs/specs/membership-provider/SPEC.md:
//! AC-3, AC-4, AC-8, AC-10): the refresh reads that lease too, and nothing else changes.

use oss_blob::{BlobStore, S3Op};
use oss_cluster::provider::{Candidates, MembershipProvider, S3LeaseProvider, Token, Trigger};
use oss_format::NodeLease;
use oss_testkit::budget;

use crate::leases::{BASE, Fleet, T0, TTL, ids, lease};

/// A live lease for `id` written straight to its register, as a node whose
/// enrolment has not reached the index yet would have.
fn unlisted(fleet: &Fleet, id: &str) {
    let lease = NodeLease::new(id, &format!("e{id}"), &format!("a{id}"), T0 + TTL);
    let mut buf = vec![0u8; 4096];
    let len = lease.write(&mut buf).unwrap();
    fleet
        .store
        .create_register(&format!("{BASE}cluster/members/lease-{id}"), &buf[..len])
        .unwrap();
}

fn names(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

#[test]
fn a_named_lease_the_index_does_not_list_is_live_and_costs_one_read() {
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    unlisted(&fleet, "x");
    let (plain, naming) = (fleet.node(), fleet.node());
    let before = fleet.total();
    let seen = plain.refresh().unwrap();
    let plain_cost = fleet.total() - before;
    assert_eq!(ids(&seen.live), ["n1"], "the index does not list x");
    let before = fleet.total();
    let seen = naming.refresh_naming(&names(&["x"])).unwrap();
    let extra = fleet.total() - before - plain_cost;
    assert_eq!(ids(&seen.live), ["n1", "x"]);
    assert_eq!(naming.current().len(), 2, "the view holds it");
    budget::check(
        "membership.join.extra_gets",
        extra,
        "one named lease beyond a refresh",
    );
    assert_eq!(fleet.count(S3Op::List), 0);
}

#[test]
fn a_name_the_index_lists_or_repeats_costs_nothing_extra() {
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    let (plain, naming) = (fleet.node(), fleet.node());
    let before = fleet.total();
    plain.refresh().unwrap();
    let plain_cost = fleet.total() - before;
    let before = fleet.total();
    naming.refresh_naming(&names(&["n1", "n1", "n1"])).unwrap();
    assert_eq!(fleet.total() - before, plain_cost);
}

#[test]
fn a_missing_lease_changes_nothing_and_its_address_is_never_in_the_view() {
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    let node = fleet.node();
    let swaps = fleet.count(S3Op::Put);
    let seen = node.refresh_naming(&names(&["ghost"])).unwrap();
    assert_eq!(ids(&seen.live), ["n1"]);
    assert_eq!(ids(&node.current()), ["n1"]);
    assert!(fleet.lease("ghost").is_none(), "no marker was created");
    assert_eq!(fleet.index(), ["n1"]);
    assert_eq!(fleet.count(S3Op::Put), swaps, "nothing was written");
}

#[test]
fn a_name_that_is_not_a_node_id_is_dropped_before_any_request() {
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    let (plain, naming) = (fleet.node(), fleet.node());
    let before = fleet.total();
    plain.refresh().unwrap();
    let plain_cost = fleet.total() - before;
    let before = fleet.total();
    naming.refresh_naming(&names(&["", "a/b", "../x"])).unwrap();
    assert_eq!(fleet.total() - before, plain_cost);
}

#[test]
fn an_hour_of_polls_with_no_change_makes_no_blob_request() {
    let fleet = Fleet::new();
    let node = fleet.node();
    node.renew(&lease("n1")).unwrap();
    let provider = S3LeaseProvider;
    let mut trigger = Trigger::new(std::time::Duration::from_secs(1), 16);
    let before = fleet.total();
    let mut token = Token::default();
    for poll in 0..1_800_u64 {
        let now = poll * 2_000;
        if let Some(Candidates { token: t, items }) = provider.poll(token).unwrap() {
            token = t;
            trigger.changed(now, &Candidates { token, items });
        }
        if let Some(named) = trigger.due(now) {
            node.refresh_naming(&named).unwrap();
        }
    }
    budget::check(
        "membership.poll.requests",
        fleet.total() - before,
        "an hour of polls at 2 s",
    );
}
