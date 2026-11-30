//! The stored model document's fields, base64 and timestamp.

use serde_json::Value;

use super::*;
use crate::knn_train_request::Pq;

fn request(pq: Option<Pq>) -> TrainRequest {
    TrainRequest {
        training_index: "t".into(),
        training_field: "v".into(),
        dimension: 3,
        space: "l2".into(),
        nlist: 4,
        nprobes: 2,
        pq,
        description: "first".into(),
        max_training_vectors: 10,
        search_size: 10,
    }
}

fn parsed(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}

// docs/specs/knn-plugin-api AC-23
#[test]
fn a_flat_document_carries_the_recorded_fields() {
    let doc = parsed(&document(
        "m1",
        &request(None),
        "n1",
        State::Created,
        b"abcd",
        "",
        1_764_331_200_123,
    ));
    assert_eq!(doc["model_id"], "m1");
    assert_eq!(doc["state"], "created");
    assert_eq!(doc["model_blob"], "YWJjZA==");
    assert_eq!(doc["timestamp"], "2025-11-28T12:00:00.123Z");
    assert_eq!(doc["description"], "first");
    assert_eq!(doc["error"], "");
    assert_eq!(doc["space_type"], "l2");
    assert_eq!(doc["dimension"], 3);
    assert_eq!(doc["engine"], "faiss");
    assert_eq!(doc["training_node_assignment"], "n1");
    assert_eq!(doc["data_type"], "float");
    assert_eq!(doc["compression_level"], "1x");
    assert_eq!(doc["model_version"], "3.10.0");
    assert_eq!(
        doc["model_definition"],
        serde_json::json!({"name": "ivf", "parameters": {
            "nprobes": 2, "nlist": 4, "encoder": {"name": "flat", "parameters": {}}}})
    );
}

// docs/specs/knn-plugin-api AC-23
#[test]
fn a_pq_document_names_its_encoder_and_a_failed_one_its_error() {
    let doc = parsed(&document(
        "m2",
        &request(Some(Pq { m: 3, code_size: 8 })),
        "n1",
        State::Failed,
        b"",
        "boom \"quoted\"",
        0,
    ));
    assert_eq!(
        doc["model_definition"]["parameters"]["encoder"],
        serde_json::json!({"name": "pq", "parameters": {"m": 3, "code_size": 8}})
    );
    assert_eq!(doc["state"], "failed");
    assert_eq!(doc["error"], "boom \"quoted\"");
    assert_eq!(doc["model_blob"], "");
    assert_eq!(doc["timestamp"], "1970-01-01T00:00:00.000Z");
}

// docs/specs/knn-plugin-api AC-23
#[test]
fn base64_matches_rfc_4648_and_the_size_bound_covers_the_document() {
    for (raw, want) in [
        (&b""[..], ""),
        (b"f", "Zg=="),
        (b"fo", "Zm8="),
        (b"foo", "Zm9v"),
        (b"foob", "Zm9vYg=="),
        (b"fooba", "Zm9vYmE="),
        (b"foobar", "Zm9vYmFy"),
    ] {
        let mut out = Vec::new();
        base64(raw, &mut out);
        assert_eq!(out, want.as_bytes());
    }
    let blob = vec![7u8; 10_000];
    let doc = document(
        "m",
        &request(None),
        "n",
        State::Created,
        &blob,
        "",
        u64::MAX / 4,
    );
    assert!(doc.len() <= document_bytes(blob.len(), 0), "{}", doc.len());
    assert_eq!(State::Training.name(), "training");
}

// docs/specs/knn-plugin-api AC-23
#[test]
fn a_leap_day_and_the_end_of_a_year_have_their_dates() {
    assert!(iso(951_782_400_000).starts_with("2000-02-29T00:00:00"));
    assert!(iso(1_735_689_599_999).starts_with("2024-12-31T23:59:59.999"));
}

// docs/specs/knn-plugin-api AC-25
#[test]
fn a_model_training_past_the_timeout_reads_as_failed_and_other_models_do_not() {
    let started = 1_764_331_200_123u64;
    let training =
        |state: State, at: u64| parsed(&document("m", &request(None), "n1", state, b"", "", at));
    let mut fresh = training(State::Training, started);
    read_stale_as_failed(&mut fresh, started + TRAINING_TIMEOUT_MS);
    assert_eq!(
        fresh["state"], "training",
        "exactly at the timeout is still training"
    );
    let mut stale = training(State::Training, started);
    read_stale_as_failed(&mut stale, started + TRAINING_TIMEOUT_MS + 1);
    assert_eq!(stale["state"], "failed");
    assert!(
        stale["error"]
            .as_str()
            .unwrap()
            .starts_with("Failed to execute training. ")
    );
    let mut done = training(State::Created, started);
    read_stale_as_failed(&mut done, started + 10 * TRAINING_TIMEOUT_MS);
    assert_eq!(done["state"], "created");
    let mut odd = serde_json::json!({"state": "training", "timestamp": "yesterday"});
    read_stale_as_failed(&mut odd, u64::MAX);
    assert_eq!(odd["state"], "training", "an unreadable time is left alone");
}

// docs/specs/knn-plugin-api AC-25
#[test]
fn a_time_written_reads_back_to_the_same_millisecond() {
    for at in [0u64, 951_782_400_000, 1_764_331_200_123, 1_735_689_599_999] {
        assert_eq!(parse_iso(&iso(at)), Some(at));
    }
}

// docs/specs/knn-plugin-api AC-28
#[test]
fn a_document_naming_an_object_has_an_empty_blob_and_its_run_length_and_crc() {
    let object = Object {
        run: "r1",
        bytes: 2_000_000,
        crc: 7,
    };
    let doc = parsed(&document_with_object(
        "m1",
        &request(None),
        "n1",
        object,
        1_764_331_200_123,
    ));
    assert_eq!(doc["state"], "created");
    assert_eq!(doc["model_blob"], "");
    assert_eq!(doc["blob_bytes"], 2_000_000);
    assert_eq!(doc["blob_crc"], 7);
    assert_eq!(doc["run"], "r1");
    assert_eq!(object_run(&doc), Some("r1"));
    // An inline model names no object.
    let inline = parsed(&document(
        "m1",
        &request(None),
        "n1",
        State::Created,
        b"abcd",
        "",
        1,
    ));
    assert_eq!(object_run(&inline), None);
}

// docs/specs/knn-plugin-api AC-30
#[test]
fn base64_decodes_what_it_encodes_and_refuses_what_is_not_base64() {
    for len in 0..12usize {
        let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
        let mut text = Vec::new();
        base64(&bytes, &mut text);
        assert_eq!(base64_decode(&text), Some(bytes), "{len}");
    }
    for bad in [&b"abc"[..], b"ab=c", b"a===", b"ab!d", b"YQ==YQ=="] {
        assert_eq!(base64_decode(bad), None, "{bad:?}");
    }
}
