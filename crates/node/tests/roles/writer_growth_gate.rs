//! A writer role whose shards take a write's new fields only once a gate
//! holds them (docs/specs/stock-shard-actions AC-18).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oss_node::writer::GrowthGate;
use oss_writer::bulk::{Item, ItemResult};
use oss_writer::index::{DEFERRED_MARK, GROWTH_MARK};
use oss_writer::mapping::Mapping;

use super::writer_role::{bulk, open, puts, rig};

struct Held(AtomicBool);

impl GrowthGate for Held {
    fn held(&self, index: &str, uuid: &str, addition: &Mapping) -> Option<Arc<Mapping>> {
        assert_eq!((index, uuid), ("logs", "logs-uuid"));
        assert!(
            addition.to_json().contains(r#""t":"#),
            "{}",
            addition.to_json()
        );
        let cluster = br#"{"properties":{"n":{"type":"integer"},"t":{"type":"keyword"}}}"#;
        self.0
            .load(Ordering::SeqCst)
            .then(|| Arc::new(Mapping::parse(cluster).expect("mapping")))
    }
}

fn reason(item: &Item) -> String {
    match &item.result {
        ItemResult::Failed { error, .. } => error.reason().to_owned(),
        other => panic!("{other:?}"),
    }
}

fn seq_no(item: &Item) -> i64 {
    match &item.result {
        ItemResult::Written { written, .. } => written.seq_no,
        other => panic!("{other:?}"),
    }
}

const GROUP: &str = concat!(
    "{\"index\":{\"_id\":\"a\"}}\n{\"n\":1}\n",
    "{\"index\":{\"_id\":\"b\"}}\n{\"t\":\"x\"}\n",
    "{\"index\":{\"_id\":\"c\"}}\n{\"n\":2}\n",
    "{\"delete\":{\"_id\":\"a\"}}\n",
);

#[test]
fn a_gated_role_stops_a_group_at_new_fields_and_takes_them_once_held() {
    let r = rig();
    let gate = Arc::new(Held(AtomicBool::new(false)));
    assert!(
        r.role
            .set_growth_gate(Arc::clone(&gate) as Arc<dyn GrowthGate>)
    );
    assert!(
        !r.role
            .set_growth_gate(Arc::clone(&gate) as Arc<dyn GrowthGate>),
        "set once"
    );
    open(&r, "logs", 1);
    let items = bulk(&r, "logs", GROUP);
    assert_eq!(seq_no(&items[0]), 0);
    let stopped = reason(&items[1]);
    let update = stopped.strip_prefix(GROWTH_MARK).expect(&stopped);
    assert!(update.contains(r#""t":{"type":"text""#), "{update}");
    assert_eq!(reason(&items[2]), DEFERRED_MARK);
    assert_eq!(reason(&items[3]), DEFERRED_MARK);
    assert_eq!(puts(&r), 1, "only the first write was logged");

    gate.0.store(true, Ordering::SeqCst);
    let rest = concat!(
        "{\"index\":{\"_id\":\"b\"}}\n{\"t\":\"x\"}\n",
        "{\"index\":{\"_id\":\"c\"}}\n{\"n\":2}\n",
        "{\"delete\":{\"_id\":\"a\"}}\n",
    );
    let items = bulk(&r, "logs", rest);
    let taken: Vec<i64> = items.iter().map(seq_no).collect();
    assert_eq!(taken, [1, 2, 3], "the group went on, in order");
}
