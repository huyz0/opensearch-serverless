//! docs/specs/ebs-settings and docs/specs/ebs-peer-reads: the local copy,
//! confirmation, publish gate, holder, peer read and zone settings are read
//! from the register at start, their variables ignored and named.

use super::{env, held};
use crate::boot::config::NodeConfig;
use crate::boot::persisted::{over, refusals, warnings};

// docs/specs/ebs-settings AC-1
#[test]
fn the_copy_settings_are_read_from_the_register_and_their_variables_ignored() {
    let local = [
        ("OSS_LOCAL_COPY_DIR", "/data/copies"),
        ("OSS_LOCAL_COPY_BYTES", "1048576"),
    ];
    let pairs = [
        local[0],
        local[1],
        ("OSS_EBS_COPY_CONFIRM", "true"),
        ("OSS_EBS_COPY_CONFIRM_WORKERS", "9"),
        ("OSS_EBS_PUBLISH_AFTER_COPIES", "observe"),
        ("OSS_EBS_MIN_COPIES", "5"),
    ];
    let none = held(&[]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &none)).expect("valid");
    let copies = c.local_copy.expect("copies");
    assert_eq!(copies.confirm, None, "the holder is off by default");
    assert_eq!(c.publish_after_copies, None, "the gate is off by default");
    let warned = warnings(&env(&pairs), &none);
    for key in [
        "serverless.copies.holder.enabled",
        "serverless.copies.confirm.workers",
        "serverless.copies.publish_gate",
        "serverless.copies.min",
    ] {
        // Each moved variable set is named with its setting.
        assert!(warned.iter().any(|w| w.contains(key)), "{key}: {warned:?}");
    }
    let set = held(&[
        ("serverless.copies.holder.enabled", "true"),
        ("serverless.copies.confirm.workers", "9"),
        ("serverless.copies.confirm.queue", "17"),
        ("serverless.copies.publish_gate", "enforce"),
        ("serverless.copies.min", "1"),
        ("serverless.copies.confirm_timeout_millis", "2500"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&local), &set)).expect("valid");
    let lane = c.local_copy.expect("copies").confirm.expect("holder on");
    assert_eq!((lane.workers, lane.queue), (9, 17));
    let gate = c.publish_after_copies.expect("gate on");
    assert!(gate.enforce);
    assert_eq!(
        (gate.rule.min_copies(), gate.rule.min_zones()),
        (1, 1),
        "zones capped at the copies, not refused"
    );
    assert_eq!(gate.deadline_millis, 2500);
}

// docs/specs/ebs-settings AC-2
#[test]
fn an_enforcing_variable_the_register_does_not_match_refuses_the_start() {
    let enforce = [("OSS_EBS_PUBLISH_AFTER_COPIES", "enforce")];
    let err = refusals(&env(&enforce), &held(&[])).expect_err("refused");
    assert!(err.contains("serverless.copies.publish_gate"), "{err}");
    let observe = held(&[("serverless.copies.publish_gate", "observe")]);
    assert!(
        refusals(&env(&enforce), &observe).is_err(),
        "observe is weaker"
    );
    let enforced = held(&[("serverless.copies.publish_gate", "enforce")]);
    assert_eq!(refusals(&env(&enforce), &enforced), Ok(()));
    let weaker = [("OSS_EBS_PUBLISH_AFTER_COPIES", "observe")];
    assert_eq!(refusals(&env(&weaker), &held(&[])), Ok(()), "only warned");
}

// docs/specs/ebs-settings AC-4
#[test]
fn the_holder_switch_leaves_a_node_that_holds_for_nobody_starting_and_warned() {
    let on = held(&[("serverless.copies.holder.enabled", "true")]);
    let c = NodeConfig::from_lookup(over(env(&[]), &on)).expect("starts");
    assert_eq!(c.local_copy, None, "no directory: no copies, nothing held");
    let warned = warnings(&env(&[]), &on);
    assert!(
        warned.iter().any(|w| w.contains("OSS_LOCAL_COPY_DIR")),
        "{warned:?}"
    );
    let holder = [
        ("OSS_LOCAL_COPY_DIR", "/data/copies"),
        ("OSS_LOCAL_COPY_BYTES", "1048576"),
    ];
    let buckets = held(&[
        ("serverless.copies.holder.enabled", "true"),
        ("serverless.buckets.enabled", "true"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&holder), &buckets)).expect("starts");
    assert_eq!(c.local_copy.expect("copies").confirm, None);
    let warned = warnings(&env(&holder), &buckets);
    assert!(warned.iter().any(|w| w.contains("buckets")), "{warned:?}");
    let c = NodeConfig::from_lookup(over(env(&holder), &on)).expect("starts");
    assert!(c.local_copy.expect("copies").confirm.is_some());
    assert!(
        !warnings(&env(&holder), &on)
            .iter()
            .any(|w| w.contains("confirms no copies")),
        "a holder is not warned"
    );
}

// docs/specs/ebs-peer-reads AC-8
#[test]
fn the_peer_read_lane_is_read_from_the_register_and_needs_local_copies() {
    let copies = [
        ("OSS_LOCAL_COPY_DIR", "/data/copies"),
        ("OSS_LOCAL_COPY_BYTES", "1048576"),
    ];
    let none = held(&[]);
    let off = NodeConfig::from_lookup(over(env(&[]), &none)).expect("valid");
    assert_eq!(off.peer_reads, None, "no local copies, nothing to serve");
    let lane = NodeConfig::from_lookup(over(env(&copies), &none)).expect("valid");
    let lane = lane.peer_reads.expect("served");
    assert_eq!((lane.workers, lane.queue), (2, 32));
    let set = held(&[
        ("serverless.copies.peer_reads.workers", "6"),
        ("serverless.copies.peer_reads.queue", "200"),
    ]);
    let lane = NodeConfig::from_lookup(over(env(&copies), &set)).expect("valid");
    let lane = lane.peer_reads.expect("served");
    assert_eq!((lane.workers, lane.queue), (6, 200));
    // A refused value takes the default; the environment never sets it.
    let bad = held(&[("serverless.copies.peer_reads.workers", "0")]);
    let mut pairs = copies.to_vec();
    pairs.push(("serverless.copies.peer_reads.queue", "7"));
    let lane = NodeConfig::from_lookup(over(env(&pairs), &bad)).expect("valid");
    let lane = lane.peer_reads.expect("served");
    assert_eq!((lane.workers, lane.queue), (2, 32));
    let warned = warnings(&env(&copies), &bad);
    assert!(
        warned
            .iter()
            .any(|w| w.contains("serverless.copies.peer_reads.workers")),
        "{warned:?}"
    );
    // Past the eight workers a lane may have.
    let many = held(&[("serverless.copies.peer_reads.workers", "9")]);
    let lane = NodeConfig::from_lookup(over(env(&copies), &many)).expect("valid");
    assert_eq!(lane.peer_reads.expect("served").workers, 2);
}

// docs/specs/ebs-peer-reads AC-9
#[test]
fn the_zone_is_the_node_attribute_the_registers_awareness_names() {
    let none = held(&[]);
    let c = NodeConfig::from_lookup(over(env(&[]), &none)).expect("valid");
    assert_eq!(c.zone, None, "no attribute, no zone");
    let pairs = [("OSS_NODE_ATTR_ZONE", " us-east-1a ")];
    let c = NodeConfig::from_lookup(over(env(&pairs), &none)).expect("valid");
    assert_eq!(c.zone.as_deref(), Some("us-east-1a"));
    let blank = [("OSS_NODE_ATTR_ZONE", "  ")];
    let c = NodeConfig::from_lookup(over(env(&blank), &none)).expect("valid");
    assert_eq!(c.zone, None);
    // The register names another attribute: that one is the zone.
    let rack = held(&[(
        "cluster.routing.allocation.awareness.attributes",
        " , rack_id,zone",
    )]);
    let pairs = [
        ("OSS_NODE_ATTR_ZONE", "us-east-1a"),
        ("OSS_NODE_ATTR_RACK_ID", "r7"),
    ];
    let c = NodeConfig::from_lookup(over(env(&pairs), &rack)).expect("valid");
    assert_eq!(c.zone.as_deref(), Some("r7"));
    // The array form, as stock writes a list.
    let array = held(&[
        ("cluster.routing.allocation.awareness.attributes.0", " "),
        (
            "cluster.routing.allocation.awareness.attributes.1",
            "rack_id",
        ),
    ]);
    let pairs = [
        ("OSS_NODE_ATTR_ZONE", "us-east-1a"),
        ("OSS_NODE_ATTR_RACK_ID", "r9"),
    ];
    let c = NodeConfig::from_lookup(over(env(&pairs), &array)).expect("valid");
    assert_eq!(c.zone.as_deref(), Some("r9"));
    // The environment never names the awareness attribute.
    let pairs = [
        ("cluster.routing.allocation.awareness.attributes", "rack_id"),
        ("OSS_NODE_ATTR_ZONE", "us-east-1a"),
    ];
    let c = NodeConfig::from_lookup(over(env(&pairs), &none)).expect("valid");
    assert_eq!(c.zone.as_deref(), Some("us-east-1a"));
}
