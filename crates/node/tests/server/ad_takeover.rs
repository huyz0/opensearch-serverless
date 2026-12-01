//! docs/specs/anomaly-detection slice 7b: an owner writes its model's
//! checkpoint, and a node that takes the detector over restores it instead
//! of searching the history.

// ARITH: slot times here are small test constants; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::{Arc, Mutex};

use oss_blob::{BlobStore, S3Op};
use oss_ext::doc_sink::{Doc, DocResult, DocSink};
use oss_ext::host::HostError;
use oss_format::Marker;
use oss_meta::CheckpointStore;
use std::time::Duration;

use oss_node::ad_route::{Flushed, Outcome, Runner, Timing, WindowSearch};
use oss_rest::RestError;
use serde_json::{Value, json};

use super::ad_routes::{ROOT, Rig, call, create, detector, json_of, rig_with, total};

const PERIOD: i64 = 10 * 60_000;
const DELAY: i64 = 60_000;
const TIMING: Timing = Timing {
    max_skew_ms: 5_000,
    visibility_lag_ms: 2_000,
};
const SPIKE: u64 = 200;

fn value_at(slot: u64) -> f64 {
    if slot == SPIKE {
        500.0
    } else {
        (slot % 10) as f64
    }
}

struct Series {
    feature: String,
    searches: Mutex<u32>,
}

impl WindowSearch for Series {
    fn search(&self, _indices: &[String], body: &Value) -> Result<Value, RestError> {
        *self.searches.lock().unwrap() += 1;
        let from = body["query"]["bool"]["filter"][0]["range"]["timestamp"]["gte"]
            .as_i64()
            .expect("a range");
        let slot = u64::try_from((from + DELAY) / PERIOD).unwrap();
        let mut bucket = json!({"key": from, "doc_count": 1});
        bucket[self.feature.as_str()] = json!({"value": value_at(slot)});
        Ok(json!({"aggregations": {"windows": {"buckets": [bucket]}}}))
    }
}

struct Sink;

impl DocSink for Sink {
    fn index(&self, _index: &str, docs: &[Doc]) -> Result<Vec<DocResult>, HostError> {
        Ok(docs
            .iter()
            .map(|_| DocResult {
                id: String::new(),
                status: 201,
            })
            .collect())
    }
}

struct Fixture {
    rig: Rig,
    id: String,
    detector: Value,
    feature: String,
}

fn fixture() -> Fixture {
    let rig = rig_with(None);
    let id = create(&rig, &detector());
    let got = json_of(&call(&rig, "GET", &format!("{ROOT}/detectors/{id}"), None));
    let stored = got["anomaly_detector"].clone();
    let feature = stored["feature_attributes"][0]["feature_id"]
        .as_str()
        .expect("a feature id")
        .to_owned();
    Fixture {
        rig,
        id,
        detector: stored,
        feature,
    }
}

/// A runner of node `node` writing a checkpoint every `every` slots.
fn runner(f: &Fixture, node: &str, every: i64) -> (Runner, Arc<Series>) {
    let search = Arc::new(Series {
        feature: f.feature.clone(),
        searches: Mutex::new(0),
    });
    let store: Arc<dyn BlobStore> = Arc::clone(&f.rig.store) as Arc<dyn BlobStore>;
    let run = Runner::new(
        &store,
        "",
        Arc::clone(&search) as Arc<dyn WindowSearch>,
        Arc::new(Sink),
        TIMING,
    )
    .expect("a runner")
    .with_checkpoints(&store, "", node, every * PERIOD)
    .expect("checkpoints");
    (run, search)
}

fn due(slot: u64) -> i64 {
    (i64::try_from(slot).unwrap() + 1) * PERIOD + TIMING.max_skew_ms + TIMING.visibility_lag_ms
}

fn run_to(run: &Runner, f: &Fixture, from: u64, to: u64) {
    for slot in from..to {
        run.run(&f.id, &f.detector, due(slot)).unwrap();
    }
}

fn marker(f: &Fixture) -> Option<Marker> {
    let store: Arc<dyn BlobStore> = Arc::clone(&f.rig.store) as Arc<dyn BlobStore>;
    CheckpointStore::new(store, "", "ad")
        .unwrap()
        .read_marker("_default_", &f.id)
        .unwrap()
        .marker
}

#[test]
fn an_owner_writes_a_checkpoint_every_interval_and_never_lists() {
    let f = fixture();
    let (run, _) = runner(&f, "node-a", 5);
    run_to(&run, &f, 100, 112);
    let Some(Marker::Live {
        last_fed_slot,
        node,
        chunks,
    }) = marker(&f)
    else {
        panic!("a checkpoint");
    };
    // The model was warmed to 99 and checkpointed there, then every 5 slots.
    assert_eq!(
        (last_fed_slot, node.as_str(), chunks.len()),
        (109, "node-a", 1)
    );
    assert_eq!(total(&f.rig, S3Op::List), 0);
}

#[test]
fn a_node_that_takes_over_restores_the_model_and_scores_as_the_owner_would() {
    // The control: one node runs every slot, spike included.
    let control = fixture();
    let (stay, _) = runner(&control, "node-a", 1);
    run_to(&stay, &control, 150, 200);
    let want = stay
        .run(&control.id, &control.detector, due(SPIKE))
        .unwrap();

    // The same series, with the owner replaced for the spike's slot.
    let f = fixture();
    let (owner, _) = runner(&f, "node-a", 1);
    run_to(&owner, &f, 150, 200);
    let (next, searches) = runner(&f, "node-b", 1);
    let got = next.run(&f.id, &f.detector, due(SPIKE)).unwrap();
    assert_eq!(got, want, "the restored model scores the spike alike");
    assert!(matches!(got, Outcome::Scored { grade, .. } if grade > 0.0));
    assert_eq!(
        *searches.searches.lock().unwrap(),
        1,
        "the window only: no history search"
    );
}

#[test]
fn without_a_checkpoint_a_takeover_searches_the_history_as_before() {
    let f = fixture();
    let (run, searches) = runner(&f, "node-a", 1000);
    // The first checkpoint is at the warm-up; the interval keeps later ones away.
    run.run(&f.id, &f.detector, due(150)).unwrap();
    assert_eq!(
        *searches.searches.lock().unwrap(),
        2,
        "history, then window"
    );
}

#[test]
fn a_writer_that_lost_the_marker_drops_its_model_and_leaves_the_newer_checkpoint() {
    let f = fixture();
    let (a, _) = runner(&f, "node-a", 1);
    run_to(&a, &f, 150, 160);
    assert_eq!(a.held(), 1);
    // A newer lineage wrote its checkpoint over the marker a loaded.
    let store: Arc<dyn BlobStore> = Arc::clone(&f.rig.store) as Arc<dyn BlobStore>;
    let marks = CheckpointStore::new(store, "", "ad").unwrap();
    let now = marks.read_marker("_default_", &f.id).unwrap().generation;
    marks
        .write("_default_", &f.id, now, 190, "node-b", 77, &[b"newer"])
        .unwrap();
    // a's claims are unbroken, so it runs slot 160 and tries to checkpoint.
    a.run(&f.id, &f.detector, due(160)).unwrap();
    assert_eq!(a.held(), 0, "the loser drops its model");
    let Some(Marker::Live {
        last_fed_slot,
        node,
        ..
    }) = marker(&f)
    else {
        panic!("a checkpoint");
    };
    assert_eq!((last_fed_slot, node.as_str()), (190, "node-b"));
}

#[test]
fn deleting_a_detector_tombstones_its_checkpoint_and_removes_the_chunks() {
    let f = fixture();
    let (run, _) = runner(&f, "node-a", 1);
    run_to(&run, &f, 150, 155);
    let Some(Marker::Live { chunks, .. }) = marker(&f) else {
        panic!("a checkpoint");
    };
    let chunk =
        oss_format::checkpoint_chunk_key("", "ad", "_default_", &f.id, chunks[0].nonce, 0).unwrap();
    assert!(f.rig.store.head(&chunk).unwrap().is_some());
    let gone = call(
        &f.rig,
        "DELETE",
        &format!("{ROOT}/detectors/{}", f.id),
        None,
    );
    assert_eq!(gone.status, 200, "{}", gone.text());
    assert_eq!(marker(&f), Some(Marker::Tombstone));
    assert!(f.rig.store.head(&chunk).unwrap().is_none());
    // A model still held by a node cannot bring the checkpoint back.
    let late = run.run(&f.id, &f.detector, due(160)).unwrap();
    assert!(matches!(
        late,
        Outcome::Scored { .. } | Outcome::Filling { .. }
    ));
    assert_eq!(marker(&f), Some(Marker::Tombstone));
    assert_eq!(run.held(), 0, "the writer that lost drops its model");
    // Deleting what is not there is still a 404 and writes nothing.
    let again = call(
        &f.rig,
        "DELETE",
        &format!("{ROOT}/detectors/{}", f.id),
        None,
    );
    assert_eq!(again.status, 404);
}

#[test]
fn a_flush_writes_what_was_fed_since_the_last_checkpoint_and_a_takeover_reads_it() {
    let control = fixture();
    let (stay, _) = runner(&control, "node-a", 1);
    run_to(&stay, &control, 150, 200);
    let want = stay
        .run(&control.id, &control.detector, due(SPIKE))
        .unwrap();

    // An interval of 1,000 slots: the cadence writes nothing; the stop does.
    let f = fixture();
    let (owner, _) = runner(&f, "node-a", 1_000);
    run_to(&owner, &f, 150, 200);
    assert!(marker(&f).is_none(), "the cadence has written nothing yet");
    let flushed = owner.flush(Duration::from_secs(5));
    assert_eq!(
        flushed,
        Flushed {
            written: 1,
            failed: 0,
            dropped: 0
        }
    );
    let Some(Marker::Live { last_fed_slot, .. }) = marker(&f) else {
        panic!("the stop's checkpoint");
    };
    assert_eq!(last_fed_slot, 199);
    // nothing is dirty now: a second flush writes nothing
    assert_eq!(owner.flush(Duration::from_secs(5)), Flushed::default());

    let (next, searches) = runner(&f, "node-b", 1_000);
    let got = next.run(&f.id, &f.detector, due(SPIKE)).unwrap();
    assert_eq!(got, want, "the model the stop wrote scores the spike alike");
    assert_eq!(*searches.searches.lock().unwrap(), 1, "no history search");
}

#[test]
fn a_flush_out_of_time_drops_what_it_did_not_write_and_says_so() {
    let f = fixture();
    let (owner, _) = runner(&f, "node-a", 1_000);
    run_to(&owner, &f, 150, 200);
    let flushed = owner.flush(Duration::ZERO);
    assert_eq!(
        flushed,
        Flushed {
            written: 0,
            failed: 0,
            dropped: 1
        }
    );
}

#[test]
fn a_flush_that_lost_the_marker_counts_a_failure_and_leaves_the_newer_checkpoint() {
    let f = fixture();
    let (a, _) = runner(&f, "node-a", 1_000);
    run_to(&a, &f, 150, 160);
    let store: Arc<dyn BlobStore> = Arc::clone(&f.rig.store) as Arc<dyn BlobStore>;
    let marks = CheckpointStore::new(store, "", "ad").unwrap();
    let now = marks.read_marker("_default_", &f.id).unwrap().generation;
    marks
        .write("_default_", &f.id, now, 190, "node-b", 77, &[b"newer"])
        .unwrap();
    assert_eq!(
        a.flush(Duration::from_secs(5)),
        Flushed {
            written: 0,
            failed: 1,
            dropped: 0
        }
    );
    let Some(Marker::Live { node, .. }) = marker(&f) else {
        panic!("a checkpoint");
    };
    assert_eq!(node, "node-b");
}
