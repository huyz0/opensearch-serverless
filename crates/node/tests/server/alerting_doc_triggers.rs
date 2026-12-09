//! docs/specs/alerting-doc-triggers: the answer of a document-level run, the
//! documents a trigger condition selects, a dry run and the first run over an
//! empty index, replayed against the stock 3.10.0 recording
//! (`fixtures/stock-plugins/alerting-doc-triggers.json`).

use crate::alerting_fake::{Fake, NoSearch};
use crate::alerting_routes::rig_service;
use crate::alerting_stock::replay_with;

use std::sync::Arc;

const SRC: &str = "compat-dt-src";
const EMPTY: &str = "compat-dt-empty";

/// The documents of the recording's source index.
const SETUP: &str = concat!(
    "{\"index\":{\"_id\":\"d1\"}}\n{\"city\":\"x\",\"kind\":\"a\"}\n",
    "{\"index\":{\"_id\":\"d2\"}}\n{\"city\":\"x\",\"kind\":\"b\"}\n",
    "{\"index\":{\"_id\":\"d3\"}}\n{\"city\":\"y\",\"kind\":\"a\"}\n",
    "{\"index\":{\"_id\":\"d4\"}}\n{\"city\":\"z\",\"kind\":\"b\"}\n",
);

fn all(_: usize) -> bool {
    true
}

// AC-1, AC-2, AC-3, AC-4, AC-5
#[test]
fn the_stock_doc_trigger_recording_replays_without_a_difference() {
    let fake = Arc::new(Fake::default());
    fake.bulk(SRC, SETUP);
    let r = rig_service(|s| {
        s.with_search(Arc::new(NoSearch))
            .with_matches(Arc::clone(&fake) as _)
    });
    let add = |index: &str, raw: &str| fake.bulk(index, raw);
    let found = replay_with(
        "alerting-doc-triggers.json",
        all,
        r,
        &[SRC, EMPTY],
        Some(&add),
    );
    assert!(found.is_empty(), "{}", found.join("\n"));
}
