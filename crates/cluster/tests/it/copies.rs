//! docs/specs/ebs-copy-confirm AC-2 to AC-5 over hand-built leases.

use oss_cluster::copies::{
    Confirmation, CopyRule, WriterCopy, enough, enough_with, holders_to_ask, holders_to_ask_with,
};
use oss_cluster::placement::ROLE_SEARCH;
use oss_format::NodeLease;

const NOW: i64 = 1_000_000;

fn lease(node: &str, ephemeral: &str, zone: Option<&str>) -> NodeLease {
    let mut lease = NodeLease::new(
        node,
        ephemeral,
        "127.0.0.1:9300",
        NOW.saturating_add(60_000),
    );
    lease.set_zone(zone.map(str::to_owned));
    lease.set_roles([ROLE_SEARCH.to_owned()]);
    lease
}

fn fleet() -> Vec<NodeLease> {
    vec![
        lease("w", "ew", Some("a")),
        lease("a1", "e-a1", Some("a")),
        lease("a2", "e-a2", Some("a")),
        lease("b1", "e-b1", Some("b")),
        lease("c1", "e-c1", Some("c")),
        lease("x", "e-x", None),
    ]
}

fn ok<'a>(node: &'a str, ephemeral: &'a str) -> Confirmation<'a> {
    Confirmation { node, ephemeral }
}

// docs/specs/ebs-copy-confirm AC-2
#[test]
fn ac2_each_live_holder_counts_once_and_nothing_else_counts() {
    let rule = CopyRule::new(3, 1).unwrap();
    let members = fleet();
    assert!(
        !enough(rule, "w", &[], &members, NOW),
        "the writer alone is one copy"
    );
    assert!(
        !enough(
            rule,
            "w",
            &[ok("a1", "e-a1"), ok("a1", "e-a1")],
            &members,
            NOW
        ),
        "a duplicate"
    );
    assert!(
        !enough(rule, "w", &[ok("a1", "e-a1"), ok("w", "ew")], &members, NOW),
        "the writer's own"
    );
    assert!(
        !enough(
            rule,
            "w",
            &[ok("a1", "e-a1"), ok("a2", "e-old")],
            &members,
            NOW
        ),
        "another process"
    );
    assert!(
        !enough(
            rule,
            "w",
            &[ok("a1", "e-a1"), ok("gone", "e")],
            &members,
            NOW
        ),
        "no lease"
    );
    let mut revoked = fleet();
    revoked[2].revoked = true;
    assert!(
        !enough(
            rule,
            "w",
            &[ok("a1", "e-a1"), ok("a2", "e-a2")],
            &revoked,
            NOW
        ),
        "revoked"
    );
    let mut expired = fleet();
    expired[2].expires_at_millis = NOW;
    assert!(
        !enough(
            rule,
            "w",
            &[ok("a1", "e-a1"), ok("a2", "e-a2")],
            &expired,
            NOW
        ),
        "expired"
    );
    assert!(enough(
        rule,
        "w",
        &[ok("a1", "e-a1"), ok("a2", "e-a2")],
        &members,
        NOW
    ));
}

// docs/specs/ebs-copy-confirm AC-3
#[test]
fn ac3_copies_must_span_the_rules_zones() {
    let members = fleet();
    let rule = CopyRule::default();
    assert!(
        !enough(rule, "w", &[ok("a1", "e-a1")], &members, NOW),
        "both in zone a"
    );
    assert!(
        !enough(rule, "w", &[ok("x", "e-x")], &members, NOW),
        "an unknown zone spans none"
    );
    assert!(enough(rule, "w", &[ok("b1", "e-b1")], &members, NOW));
    assert!(
        !enough(
            rule,
            "w",
            &[ok("a1", "e-a1"), ok("b1", "e-old")],
            &members,
            NOW
        ),
        "a stale process's zone does not count"
    );
    let mut expired = fleet();
    expired[3].expires_at_millis = NOW;
    assert!(
        !enough(
            rule,
            "w",
            &[ok("a1", "e-a1"), ok("b1", "e-b1")],
            &expired,
            NOW
        ),
        "nor an expired one's"
    );
    assert!(enough(
        CopyRule::new(2, 1).unwrap(),
        "w",
        &[ok("a1", "e-a1")],
        &members,
        NOW
    ));
    assert!(!enough(
        CopyRule::new(3, 3).unwrap(),
        "w",
        &[ok("b1", "e-b1"), ok("a1", "e-a1")],
        &members,
        NOW
    ));
    assert!(enough(
        CopyRule::new(3, 3).unwrap(),
        "w",
        &[ok("b1", "e-b1"), ok("c1", "e-c1")],
        &members,
        NOW
    ));
}

// docs/specs/ebs-copy-confirm AC-4
#[test]
fn ac4_the_holders_asked_cover_the_zones_first_then_follow_the_ranking() {
    let members = fleet();
    let rule = CopyRule::default();
    let ask = |rule, ranked: &[&'static str], excluded: &[&str], members: &[NodeLease]| {
        holders_to_ask(rule, "w", ranked, excluded, members, NOW)
    };
    assert_eq!(ask(rule, &["b1", "a1", "c1"], &[], &members), ["b1"]);
    assert_eq!(
        ask(rule, &["a1", "b1"], &[], &members),
        ["b1"],
        "one holder in another zone is enough"
    );
    assert_eq!(
        ask(
            rule,
            &["w", "gone", "a1", "a2", "x", "c1", "b1"],
            &[],
            &members
        ),
        ["c1"],
        "the writer and nodes with no lease skipped"
    );
    let mut dead = fleet();
    dead[3].revoked = true;
    dead[4].expires_at_millis = NOW;
    assert_eq!(
        ask(rule, &["b1", "c1", "a1"], &[], &dead),
        ["a1"],
        "revoked and expired skipped"
    );
    assert_eq!(
        ask(rule, &["b1", "c1"], &["b1"], &members),
        ["c1"],
        "a refusing holder replaced"
    );
    let three = CopyRule::new(3, 3).unwrap();
    assert_eq!(three.max_asked(), 3);
    assert_eq!(
        ask(three, &["a1", "a2", "x", "b1", "c1"], &[], &members),
        ["b1", "c1"]
    );
    let four = CopyRule::new(4, 2).unwrap();
    assert_eq!(
        ask(four, &["a1", "a2", "x", "b1"], &[], &members),
        ["b1", "a1", "a2"]
    );
    assert_eq!(
        ask(rule, &["a1", "a2"], &[], &members),
        ["a1"],
        "a short fleet"
    );
    assert!(!enough(rule, "w", &[ok("a1", "e-a1")], &members, NOW));
    assert!(ask(rule, &[], &[], &members).is_empty());
    let mut unknown_writer = fleet();
    unknown_writer[0].set_zone(None);
    assert_eq!(
        ask(rule, &["x", "a1", "a2", "b1"], &[], &unknown_writer),
        ["a1", "b1"],
        "a writer of no zone needs two zones from its holders"
    );
    let one = CopyRule::new(1, 1).unwrap();
    assert!(
        ask(one, &["a1"], &[], &members).is_empty(),
        "the writer is enough"
    );
    // The writer's copy is in some zone, named or not: one zone holds.
    assert!(ask(one, &["x", "a1", "b1"], &[], &unknown_writer).is_empty());
    assert!(enough(one, "w", &[], &unknown_writer, NOW));
}

// docs/specs/ebs-copy-confirm AC-4: every rule, every ranking of a fleet
#[test]
fn ac4_the_holders_asked_never_pass_the_bound_and_meet_a_rule_the_fleet_can() {
    let members = fleet();
    let nodes = ["a1", "a2", "b1", "c1", "x"];
    for copies in 1..=6 {
        for zones in 1..=copies {
            let rule = CopyRule::new(copies, zones).unwrap();
            for rotate in 0..nodes.len() {
                let mut ranked = nodes.to_vec();
                ranked.rotate_left(rotate);
                let asked = holders_to_ask(rule, "w", &ranked, &[], &members, NOW);
                assert!(asked.len() <= rule.max_asked(), "{rule:?} {ranked:?}");
                let all: Vec<Confirmation<'_>> = nodes
                    .iter()
                    .map(|n| {
                        ok(
                            n,
                            members
                                .iter()
                                .find(|l| l.node_id == *n)
                                .unwrap()
                                .ephemeral_id
                                .as_str(),
                        )
                    })
                    .collect();
                let confirmed: Vec<Confirmation<'_>> = all
                    .iter()
                    .filter(|c| asked.contains(&c.node))
                    .copied()
                    .collect();
                assert_eq!(
                    enough(rule, "w", &confirmed, &members, NOW),
                    enough(rule, "w", &all, &members, NOW),
                    "{rule:?} {ranked:?}: the asked meet the rule whenever the whole fleet does"
                );
            }
        }
    }
}

// docs/specs/ebs-copy-confirm AC-5
#[test]
fn ac5_a_rule_out_of_bounds_is_refused() {
    for (copies, zones) in [(0, 0), (9, 1), (2, 0), (2, 3)] {
        assert!(CopyRule::new(copies, zones).is_err(), "{copies} {zones}");
    }
    let rule = CopyRule::new(8, 8).unwrap();
    assert_eq!(
        (rule.min_copies(), rule.min_zones(), rule.max_asked()),
        (8, 8, 8)
    );
    assert_eq!(CopyRule::new(5, 2).unwrap().max_asked(), 4);
    assert_eq!(CopyRule::default(), CopyRule::new(2, 2).unwrap());
}

// docs/specs/ebs-copy-confirm AC-34
#[test]
fn ac34_a_writer_with_no_zone_spans_one_zone_and_no_more() {
    let members = vec![
        lease("w", "ew", None),
        lease("a1", "e-a1", Some("a")),
        lease("x", "e-x", None),
    ];
    let one = CopyRule::new(1, 1).unwrap();
    assert!(enough(one, "w", &[], &members, NOW), "the writer alone");
    assert!(
        holders_to_ask(one, "w", &["a1", "x"], &[], &members, NOW).is_empty(),
        "nothing to ask"
    );
    let two_zones = CopyRule::new(2, 2).unwrap();
    assert!(
        !enough(two_zones, "w", &[ok("x", "e-x")], &members, NOW),
        "two copies, no named zone"
    );
    assert!(
        !enough(two_zones, "w", &[ok("a1", "e-a1")], &members, NOW),
        "the writer's zone may be a"
    );
}

// docs/specs/ebs-drain AC-1
#[test]
fn ac1_a_holder_without_the_search_role_neither_counts_nor_is_asked() {
    let rule = CopyRule::new(2, 2).unwrap();
    let mut members = fleet();
    assert!(enough(rule, "w", &[ok("b1", "e-b1")], &members, NOW));
    // b1 drains: its lease no longer says search.
    members
        .iter_mut()
        .find(|l| l.node_id == "b1")
        .unwrap()
        .set_roles(Vec::<String>::new());
    assert!(!enough(rule, "w", &[ok("b1", "e-b1")], &members, NOW));
    let asked = holders_to_ask(rule, "w", &["b1", "c1"], &[], &members, NOW);
    assert_eq!(asked, ["c1"]);
}

// docs/specs/ebs-drain AC-1
#[test]
fn ac1_with_no_writer_copy_the_rule_is_all_holders() {
    let rule = CopyRule::new(2, 2).unwrap();
    let members = fleet();
    assert!(!enough_with(
        rule,
        WriterCopy::Absent,
        &[ok("b1", "e-b1")],
        &members,
        NOW
    ));
    assert!(!enough_with(
        rule,
        WriterCopy::Absent,
        &[ok("a1", "e-a1"), ok("a2", "e-a2")],
        &members,
        NOW
    ));
    assert!(enough_with(
        rule,
        WriterCopy::Absent,
        &[ok("a1", "e-a1"), ok("b1", "e-b1")],
        &members,
        NOW
    ));
    let asked = holders_to_ask_with(
        rule,
        WriterCopy::Absent,
        &["a1", "a2", "b1", "c1"],
        &[],
        &members,
        NOW,
    );
    assert_eq!(asked.len(), 2);
    assert!(asked.contains(&"a1") && (asked.contains(&"b1") || asked.contains(&"c1")));
    let one = CopyRule::new(1, 1).unwrap();
    assert!(
        !enough_with(one, WriterCopy::Absent, &[], &members, NOW),
        "nothing at all"
    );
    assert!(enough_with(
        one,
        WriterCopy::Absent,
        &[ok("x", "e-x")],
        &members,
        NOW
    ));
    // With no writer, the one zone is spanned by a node that names one.
    assert_eq!(
        holders_to_ask_with(one, WriterCopy::Absent, &["x", "a1"], &[], &members, NOW),
        ["a1"]
    );
    // The drainer itself is excluded, whatever the ranking says.
    assert_eq!(
        holders_to_ask_with(
            rule,
            WriterCopy::Absent,
            &["w", "b1", "a1"],
            &["w"],
            &members,
            NOW
        ),
        ["b1", "a1"]
    );
}

// docs/specs/ebs-drain AC-4
#[test]
fn ac4_the_object_stores_copy_counts_once_in_a_zone_of_its_own() {
    let rule = CopyRule::new(2, 2).unwrap();
    let members = fleet();
    let s3 = WriterCopy::Regional;
    assert!(!enough_with(rule, s3, &[], &members, NOW), "one copy");
    // Any one holder makes two copies in two zones, whatever its zone.
    for (node, ephemeral) in [("a1", "e-a1"), ("b1", "e-b1"), ("x", "e-x")] {
        assert!(
            enough_with(rule, s3, &[ok(node, ephemeral)], &members, NOW),
            "{node}"
        );
    }
    let three = CopyRule::new(3, 3).unwrap();
    assert!(!enough_with(
        three,
        s3,
        &[ok("a1", "e-a1"), ok("a2", "e-a2")],
        &members,
        NOW
    ));
    assert!(enough_with(
        three,
        s3,
        &[ok("a1", "e-a1"), ok("b1", "e-b1")],
        &members,
        NOW
    ));
    // One holder asked for two copies in two zones, two in distinct zones
    // for three in three, and no node is skipped as the writer.
    assert_eq!(
        holders_to_ask_with(rule, s3, &["w", "a1"], &[], &members, NOW),
        ["w"]
    );
    assert_eq!(
        holders_to_ask_with(three, s3, &["a1", "a2", "b1"], &[], &members, NOW),
        ["a1", "b1"]
    );
}
