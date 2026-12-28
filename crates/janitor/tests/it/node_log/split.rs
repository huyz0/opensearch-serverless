//! A dead node's log holding records of a unit a split retired
//! (docs/specs/unit-split-mover AC-6).

use oss_cluster::routing::{ShardMode, UnitLayout};
use oss_format::{IndexRecord, ShardKey};
use oss_janitor::node_log::Collected;

use super::{DEAD, Rig, T0};

#[test]
fn a_unit_a_split_retired_needs_nothing_while_the_unit_of_a_pending_split_is_judged() {
    let whole = UnitLayout::initial(ShardMode::Adaptive, 1).unwrap();
    let split = whole.plan_split(0).unwrap();
    for (layout, want) in [
        (whole.apply(split).unwrap(), Collected::Collected),
        (whole.with_pending(split).unwrap(), Collected::StillNeeded),
    ] {
        let mut rig = Rig::new();
        let (mut bytes, mut record) = (vec![0u8; 4096], IndexRecord::new("sp", "u1", 3));
        let n = layout.to_record().write(&mut bytes).unwrap();
        bytes.truncate(n);
        record.unit_layout = Some(&bytes);
        rig.descriptors
            .create(&record, T0, &mut vec![0u8; 8192])
            .unwrap();
        rig.log.named.push(ShardKey::new("u1", 0, Some("sp")));
        rig.log.max.insert(("u1".into(), 0), 10);
        // Even a head still the dead node's: nothing reads a retired unit again.
        rig.heads.acquire("sp", 0, DEAD, "e2", Some("u1")).unwrap();
        assert_eq!(rig.run(false), want, "{layout:?}");
    }
}
