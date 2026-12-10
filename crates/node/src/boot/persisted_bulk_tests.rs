//! docs/specs/ebs-recopy-time AC-5: the holder's bulk lane is read from the
//! register at start, and exists only beside the writers' lane.

use super::{env, held};
use crate::boot::config::NodeConfig;
use crate::boot::persisted::{over, warnings};

#[test]
fn the_bulk_lane_is_read_from_the_register_and_needs_confirmations_on() {
    let on = [
        ("OSS_LOCAL_COPY_DIR", "/data/copies"),
        ("OSS_LOCAL_COPY_BYTES", "1048576"),
    ];
    const HOLDER: (&str, &str) = ("serverless.copies.holder.enabled", "true");
    let bulk = |config: NodeConfig| config.local_copy.and_then(|c| c.confirm_bulk);
    let off = NodeConfig::from_lookup(over(env(&on), &held(&[]))).expect("valid");
    assert_eq!(bulk(off), None, "no confirmations, no bulk lane");
    let none = held(&[HOLDER]);
    let lane = bulk(NodeConfig::from_lookup(over(env(&on), &none)).expect("valid"));
    let lane = lane.expect("a bulk lane");
    assert_eq!((lane.workers, lane.queue), (2, 64));
    let set = held(&[
        HOLDER,
        ("serverless.copies.confirm.bulk_workers", "6"),
        ("serverless.copies.confirm.bulk_queue", "200"),
    ]);
    let lane = bulk(NodeConfig::from_lookup(over(env(&on), &set)).expect("valid"));
    assert_eq!(lane.map(|l| (l.workers, l.queue)), Some((6, 200)));
    // A refused value takes the default; the environment never sets it.
    let bad = held(&[HOLDER, ("serverless.copies.confirm.bulk_workers", "0")]);
    let mut pairs = on.to_vec();
    pairs.push(("serverless.copies.confirm.bulk_queue", "7"));
    let lane = bulk(NodeConfig::from_lookup(over(env(&pairs), &bad)).expect("valid"));
    assert_eq!(lane.map(|l| (l.workers, l.queue)), Some((2, 64)));
    let warned = warnings(&env(&on), &bad);
    assert!(
        warned
            .iter()
            .any(|w| w.contains("serverless.copies.confirm.bulk_workers")),
        "{warned:?}"
    );
}
