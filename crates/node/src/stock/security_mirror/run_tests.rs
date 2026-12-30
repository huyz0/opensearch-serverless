//! The designated member's mirror passes; compiled only under `#[cfg(test)]`.

use std::sync::Mutex;

use base64::Engine as _;
use oss_blob::{BlobStore, Emulator};
use serde_json::json;

use super::super::super::data_plane::{INDEX, routing, test_state};
use super::super::read::CONFIG_INDEX;
use oss_stock_cluster_state::routing::IndexRoutingTable;

use super::*;

fn with_mirror_attribute(state: &mut ClusterState, ids: &[&str]) {
    for id in ids {
        let mut node = state.nodes.nodes.iter().next().unwrap().1.clone();
        node.id = (*id).to_owned();
        node.attributes
            .push((MIRROR_ATTRIBUTE.to_owned(), "true".to_owned()));
        state.nodes.nodes.insert((*id).to_owned(), node);
    }
}

fn config_state(local: &str) -> ClusterState {
    let mut state = test_state(9, local, &[]);
    let mut index = IndexRoutingTable::clone(state.routing_table.indices.get(INDEX).unwrap());
    index.index.name = CONFIG_INDEX.to_owned();
    index.index.uuid = "sec".to_owned();
    let mut shard = index.shards.get(&0).unwrap().clone();
    shard.shards = vec![routing(
        local,
        true,
        oss_stock_cluster_state::routing::shard::state::STARTED,
        "a",
    )];
    index.shards.insert(0, shard);
    state
        .routing_table
        .indices
        .insert(CONFIG_INDEX.to_owned(), Arc::new(index));
    state
}

#[test]
fn the_lowest_member_announcing_the_mirror_writes_it() {
    let mut state = test_state(1, "m2", &[]);
    assert!(!designated(&state, "m2"), "no member announces it");
    with_mirror_attribute(&mut state, &["m2", "m3"]);
    assert!(designated(&state, "m2"));
    assert!(!designated(&state, "m3"));
    with_mirror_attribute(&mut state, &["m1"]);
    assert!(!designated(&state, "m2"));
}

struct Docs(Mutex<u64>);

impl Fetch for Docs {
    fn get(&self, _: &DiscoveryNode, _: &str, id: &str) -> Result<Option<Stored>, String> {
        let inner = json!({"_meta": {"type": id, "config_version": 2}, "e": {}});
        let encoded = base64::engine::general_purpose::STANDARD.encode(inner.to_string());
        Ok(Some(Stored {
            order: MirrorDocOrder {
                primary_term: 1,
                seq_no: *self.0.lock().unwrap(),
            },
            source: json!({ id: encoded }).to_string().into_bytes(),
        }))
    }
}

#[test]
fn a_pass_publishes_only_on_the_designate_and_only_with_a_config_index() {
    let store = Arc::new(Emulator::new(1 << 30, 3));
    let state = Arc::new(Mutex::new(None::<Arc<ClusterState>>));
    let seen = Arc::clone(&state);
    let mirror = Mirror {
        local: "m1".to_owned(),
        applied: Arc::new(move || seen.lock().unwrap().clone()),
        fetch: Box::new(Docs(Mutex::new(4))),
        publisher: Publisher::new(store.clone(), "b/"),
    };
    assert_eq!(mirror.pass("n0"), None, "no state yet");
    let mut s = config_state("m1");
    *state.lock().unwrap() = Some(Arc::new(s.clone()));
    assert_eq!(mirror.pass("n1"), None, "not designated");
    with_mirror_attribute(&mut s, &["m1"]);
    *state.lock().unwrap() = Some(Arc::new(s));
    assert_eq!(mirror.pass("n2"), Some(Ok(Published::Changed)));
    assert_eq!(mirror.pass("n3"), Some(Ok(Published::Heartbeat)));
    let mut none = test_state(9, "m1", &[]);
    with_mirror_attribute(&mut none, &["m1"]);
    *state.lock().unwrap() = Some(Arc::new(none));
    let before = store.meter().total();
    assert_eq!(mirror.pass("n4"), None, "no config index, no request");
    assert_eq!(store.meter().total(), before);
}

#[test]
fn a_nudge_before_the_loop_runs_is_dropped_and_after_it_wakes_it() {
    let nudge = Nudge::default();
    nudge.nudge();
    let (wake, woken) = sync_channel(1);
    nudge.0.set(wake).unwrap();
    nudge.nudge();
    nudge.nudge();
    assert!(woken.try_recv().is_ok());
    assert!(
        woken.try_recv().is_err(),
        "a second nudge while one waits is dropped"
    );
}
