//! docs/specs/placement-hand-back: a writer hands a shard being written to
//! the node placement now names, once that node has been a member for the
//! settle period.

// ARITH: test arithmetic on counts; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

#[path = "hand_back_support/mod.rs"]
mod hand_back;

use std::sync::Arc;

use hand_back::support::*;
use hand_back::*;
use oss_blob::{BlobStore, S3Op};
use oss_cluster::placement::{ShardKey, owner};
use oss_node::writer::{HAND_BACK_PER_PASS, Takeover};
use oss_writer::bulk::ItemResult;

const SETTLE: i64 = 1_000;

#[cfg(feature = "reader")]
#[test]
fn branch_join_moves_a_busy_shard_by_its_partition_and_preserves_documents() {
    use oss_cluster::placement::publication_key;
    use oss_node::cluster_owner::{BulkSend, ClusterRoutes};
    use oss_node::forward::ForwardError;
    use oss_node::push_link::Leases;
    use oss_transport::actions::write::{BulkRequest, BulkResponse};
    struct Local;
    impl Leases for Local {
        fn current(&self) -> Arc<[oss_format::NodeLease]> {
            fleet(&[]).into()
        }
    }
    impl BulkSend for Local {
        fn prepare(
            &self,
            node: &str,
            _: &oss_transport::actions::placement::PrepareRequest,
        ) -> Result<oss_transport::actions::placement::PrepareResponse, ForwardError> {
            assert_eq!(node, "node-2");
            // Exercise cold takeover when the joiner lacks warm prepare.
            Err(ForwardError::Failed(
                oss_transport::client::CallError::Remote(
                    oss_transport::exception::RemoteException::action_not_found(
                        "internal:serverless/placement/prepare",
                    ),
                ),
            ))
        }

        fn bulk(&self, _: &str, _: &BulkRequest<'_>) -> Result<BulkResponse, ForwardError> {
            panic!("the only member owns all shards before the join")
        }
    }
    // Deliberately choose a shard that unpartitioned placement would keep.
    let ids = ["node-1", "node-2"];
    let name = (0..1000)
        .map(|n| format!("moving-{n}"))
        .find(|n| {
            owner(ShardKey::new(n, 0), ids) == Some("node-1")
                && owner(publication_key(n, 0), ids) == Some("node-2")
        })
        .unwrap();
    let c = cluster();
    create(&c, &name, &format!("u{name}"));
    let one = node_routed(
        &c,
        "node-1",
        1,
        false,
        Some(Takeover::from_leases(
            &oss_node::meta_registers::MetaRegisters::default(),
            c.store.clone(),
            "",
            "node-1",
            1,
            1 << 20,
        )),
        |routes| {
            Arc::new(
                ClusterRoutes::new(routes, Local, Local, "node-1")
                    .with_publication_partitions(true),
            )
        },
    );
    assert!(matches!(
        write_in(&one.role, &name, "1"),
        ItemResult::Written { .. }
    ));
    let joined = fleet(&[member("node-2", 0, 0)]);
    one.role.set_hand_back(false);
    assert_eq!(one.role.hand_back(&joined, 0, 0, "node-1"), 0);
    one.role.set_hand_back(true);
    assert_eq!(one.role.hand_back(&joined, 1, 0, "node-1"), 1);
    assert_eq!(head_owner(&c, &name), None);
    let two = node(
        &c,
        "node-2",
        1,
        false,
        Some(Takeover::from_leases(
            &oss_node::meta_registers::MetaRegisters::default(),
            c.store.clone(),
            "",
            "node-2",
            1,
            1 << 20,
        )),
    );
    let ItemResult::Written { written, .. } = write_in(&two.role, &name, "1") else {
        panic!("missing takeover")
    };
    assert_eq!(written.outcome, oss_writer::index::Outcome::Updated);
    assert_eq!(head_owner(&c, &name).as_deref(), Some("node-2"));
}

#[test]
fn a_shard_placement_gives_a_settled_member_is_handed_back_with_its_head() {
    let names = placed_on("node-2", 1);
    let (c, one) = writing(&names, true);
    let members = fleet(&[member("node-2", 0, 0)]);
    assert_eq!(one.role.hand_back(&members, 0, 0, "node-1"), 1);
    assert!(!one.role.held(&format!("u{}", names[0]), 0));
    assert_eq!(head_owner(&c, &names[0]), None, "the head was given back");
    assert_eq!(one.role.handed_back(), 1);
}

#[test]
fn the_new_owner_takes_a_handed_back_shard_with_its_documents() {
    let names = placed_on("node-2", 1);
    let (c, one) = writing(&names, true);
    assert_eq!(
        one.role
            .hand_back(&fleet(&[member("node-2", 0, 0)]), 0, 0, "node-1"),
        1
    );
    let store: Arc<dyn BlobStore> = c.store.clone();
    let two = node(
        &c,
        "node-2",
        1,
        false,
        Some(Takeover::from_leases(
            &oss_node::meta_registers::MetaRegisters::default(),
            store,
            "",
            "node-2",
            1,
            1 << 20,
        )),
    );
    match write_in(&two.role, &names[0], "1") {
        ItemResult::Written { written, .. } => {
            assert_eq!(written.outcome, oss_writer::index::Outcome::Updated);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(head_owner(&c, &names[0]).as_deref(), Some("node-2"));
}

#[test]
fn with_the_setting_off_nothing_moves_and_nothing_is_asked() {
    let names = placed_on("node-2", 1);
    let (c, one) = writing(&names, false);
    let before = requests(&c);
    assert_eq!(
        one.role
            .hand_back(&fleet(&[member("node-2", 0, 0)]), 0, 0, "node-1"),
        0
    );
    assert!(one.role.held(&format!("u{}", names[0]), 0));
    assert_eq!(requests(&c), before);
}

#[test]
fn a_shard_placement_keeps_here_stays_and_nothing_is_asked() {
    let names = placed_on("node-1", 2);
    let (c, one) = writing(&names, true);
    let before = requests(&c);
    assert_eq!(
        one.role
            .hand_back(&fleet(&[member("node-2", 0, 0)]), 0, 0, "node-1"),
        0
    );
    assert_eq!(requests(&c), before);
}

#[test]
fn a_member_is_not_given_a_shard_until_it_has_been_seen_for_the_settle_period() {
    let names = placed_on("node-2", 1);
    let (_c, one) = writing(&names, true);
    let members = fleet(&[member("node-2", 0, 0)]);
    assert_eq!(one.role.hand_back(&members, 0, SETTLE, "node-1"), 0);
    assert_eq!(
        one.role.hand_back(&members, SETTLE - 1, SETTLE, "node-1"),
        0
    );
    assert_eq!(one.role.hand_back(&members, SETTLE, SETTLE, "node-1"), 1);
}

#[test]
fn a_member_at_its_cap_is_not_given_a_shard() {
    let names = placed_on("node-2", 1);
    let (_c, one) = writing(&names, true);
    assert_eq!(
        one.role
            .hand_back(&fleet(&[member("node-2", 4, 4)]), 0, 0, "node-1"),
        0
    );
    assert!(one.role.held(&format!("u{}", names[0]), 0));
}

#[test]
fn an_idle_shard_stays_where_it_is() {
    let names = placed_on("node-2", 1);
    let (_c, one) = writing(&names, true);
    one.role.set_hand_back_active_millis(0);
    std::thread::sleep(std::time::Duration::from_millis(5));
    assert_eq!(
        one.role
            .hand_back(&fleet(&[member("node-2", 0, 0)]), 0, 0, "node-1"),
        0
    );
    assert!(one.role.held(&format!("u{}", names[0]), 0));
}

#[test]
fn a_node_missing_from_the_members_moves_nothing() {
    let names = placed_on("node-2", 1);
    let (_c, one) = writing(&names, true);
    assert_eq!(
        one.role
            .hand_back(&[member("node-2", 0, 0)], 0, 0, "node-1"),
        0
    );
}

#[test]
fn a_revoked_member_is_not_a_placement_owner() {
    // Placement over node-1 and node-3 gives these to node-3; counting the
    // revoked node-2 it would give them to node-2.
    let names: Vec<String> = (0..)
        .map(|i| format!("ix{i}"))
        .filter(|name| {
            let key = ShardKey::new(name, 0);
            owner(key, ["node-1", "node-3"]) == Some("node-3")
                && owner(key, ["node-1", "node-2", "node-3"]) == Some("node-2")
        })
        .take(1)
        .collect();
    let (_c, one) = writing(&names, true);
    let mut gone = member("node-2", 0, 0);
    gone.revoked = true;
    let members = fleet(&[gone, member("node-3", 0, 0)]);
    assert_eq!(one.role.hand_back(&members, 0, 0, "node-1"), 1);
}

#[test]
fn one_pass_moves_at_most_its_share_and_the_next_pass_moves_the_rest() {
    let names = placed_on("node-2", HAND_BACK_PER_PASS + 2);
    let (_c, one) = writing(&names, true);
    // The count is under test, not the time: a loaded runner must not end
    // a pass at the floor before its share is moved.
    one.role.set_hand_back_pass_floor_millis(60_000);
    let members = fleet(&[member("node-2", 0, 0)]);
    assert_eq!(
        one.role.hand_back(&members, 0, 0, "node-1"),
        HAND_BACK_PER_PASS
    );
    assert_eq!(one.role.hand_back(&members, 1, 0, "node-1"), 2);
    assert_eq!(one.role.hand_back(&members, 2, 0, "node-1"), 0);
}

#[test]
fn a_pass_out_of_time_moves_nothing_more_and_the_next_moves_the_rest() {
    let names = placed_on("node-2", 3);
    let (_c, one) = writing(&names, true);
    let members = fleet(&[member("node-2", 0, 0)]);
    // A settle of 0 ms and no floor leave a pass no time at all.
    one.role.set_hand_back_pass_floor_millis(0);
    assert_eq!(one.role.hand_back(&members, 0, 0, "node-1"), 0);
    one.role.set_hand_back_pass_floor_millis(60_000);
    assert_eq!(one.role.hand_back(&members, 1, 0, "node-1"), 3);
}

#[test]
fn a_pass_over_an_unchanged_fleet_with_nothing_to_move_asks_nothing() {
    let names = placed_on("node-2", 1);
    let (c, one) = writing(&names, true);
    let members = fleet(&[member("node-2", 0, 0)]);
    assert_eq!(one.role.hand_back(&members, 0, 0, "node-1"), 1);
    let before = requests(&c);
    for now in 1..5 {
        assert_eq!(one.role.hand_back(&members, now, 0, "node-1"), 0);
    }
    assert_eq!(requests(&c), before);
}

#[test]
fn a_joiner_one_below_its_cap_is_sent_one_shard_by_one_of_two_senders() {
    let names: Vec<String> = (0..)
        .map(|i| format!("ix{i}"))
        .filter(|n| owner(ShardKey::new(n, 0), ["node-1", "node-2", "node-3"]) == Some("node-3"))
        .take(2)
        .collect();
    let (_c, one) = writing(&names, true);
    // node-1 sorts first among node-3's senders, so it sends the one shard.
    let members = vec![
        member("node-1", 0, 0),
        member("node-2", 0, 0),
        member("node-3", 3, 4),
    ];
    assert_eq!(one.role.hand_back(&members, 0, 0, "node-1"), 1);
    // As node-2 would judge it, nothing is sent.
    let (_c2, other) = writing(&names, true);
    let as_two = vec![
        member("node-1", 0, 0),
        member("node-2", 0, 0),
        member("node-3", 3, 4),
    ];
    assert_eq!(other.role.hand_back(&as_two, 0, 0, "node-2"), 0);
}

#[test]
fn a_hand_back_costs_what_the_table_says() {
    use oss_testkit::budget;
    let names = placed_on("node-2", 1);
    let (c, one) = writing(&names, true);
    let lists = c.store.meter().count(S3Op::List);
    // The holder's side: the shard owes a commit, so it is published, then
    // its head is given back.
    let before = requests(&c);
    assert_eq!(
        one.role
            .hand_back(&fleet(&[member("node-2", 0, 0)]), 0, 0, "node-1"),
        1
    );
    budget::check(
        "placement.hand_back.holder.requests",
        requests(&c) - before,
        "publish and head release of one shard",
    );
    // The taker's first write opens the shard from the published commit.
    let store: Arc<dyn BlobStore> = c.store.clone();
    let two = node(
        &c,
        "node-2",
        1,
        false,
        Some(Takeover::from_leases(
            &oss_node::meta_registers::MetaRegisters::default(),
            store,
            "",
            "node-2",
            1,
            1 << 20,
        )),
    );
    let before = requests(&c);
    assert!(matches!(
        write_in(&two.role, &names[0], "2"),
        ItemResult::Written { .. }
    ));
    budget::check(
        "placement.hand_back.taker.requests",
        requests(&c) - before,
        "the new owner's take and its first write",
    );
    budget::check(
        "placement.hand_back.lists",
        c.store.meter().count(S3Op::List) - lists,
        "LISTs on either side",
    );
}

/// Index names whose shard 0 placement over `fleet` gives to `to`, `n` of
/// them, among those that `before` placed on node-1.
fn moved_by(before: &[&str], fleet: &[&str], to: &str, n: usize) -> Vec<String> {
    (0..)
        .map(|i| format!("ix{i}"))
        .filter(|name| owner(ShardKey::new(name, 0), before.iter().copied()) == Some("node-1"))
        .filter(|name| owner(ShardKey::new(name, 0), fleet.iter().copied()) == Some(to))
        .take(n)
        .collect()
}

#[test]
fn a_shard_placed_here_goes_to_a_writer_that_joins_later() {
    let fleet3 = ["node-1", "node-2", "node-3"];
    let joined = moved_by(&["node-1", "node-2"], &fleet3, "node-3", 1);
    let stays = moved_by(&["node-1", "node-2"], &fleet3, "node-1", 1);
    let names: Vec<String> = joined.iter().chain(&stays).cloned().collect();
    let (_c, one) = writing(&names, true);
    let two = [member("node-1", 0, 0), member("node-2", 0, 0)];
    assert_eq!(
        one.role.hand_back(&two, 0, 0, "node-1"),
        0,
        "all placed here"
    );
    let three = [
        member("node-1", 0, 0),
        member("node-2", 0, 0),
        member("node-3", 0, 0),
    ];
    assert_eq!(
        one.role.hand_back(&three, 1, 0, "node-1"),
        1,
        "the joiner's"
    );
    assert!(!one.role.held(&format!("u{}", joined[0]), 0));
    assert!(one.role.held(&format!("u{}", stays[0]), 0));
}

#[test]
fn a_shard_whose_owner_leaves_is_placed_again_over_every_writer() {
    // Placed on node-3, which is full, so it stays here; node-3 leaving
    // makes node-2 its owner, which takes it.
    let names: Vec<String> = (0..)
        .map(|i| format!("ix{i}"))
        .filter(|n| {
            owner(ShardKey::new(n, 0), ["node-1", "node-2", "node-3"]) == Some("node-3")
                && owner(ShardKey::new(n, 0), ["node-1", "node-2"]) == Some("node-2")
        })
        .take(1)
        .collect();
    let (_c, one) = writing(&names, true);
    let full = [
        member("node-1", 0, 0),
        member("node-2", 0, 0),
        member("node-3", 4, 4),
    ];
    assert_eq!(
        one.role.hand_back(&full, 0, 0, "node-1"),
        0,
        "node-3 is full"
    );
    let left = [member("node-1", 0, 0), member("node-2", 0, 0)];
    assert_eq!(
        one.role.hand_back(&left, 1, 0, "node-1"),
        1,
        "node-2 takes it"
    );
}
