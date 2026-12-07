//! The node's JSON answer mapped onto response messages.

use super::*;
use prost_reflect::ReflectMessage;
use serde_json::json;

fn built(name: &str, json: &Json) -> Result<DynamicMessage, Status> {
    message(&super::super::schema::message(name), json, name)
}

fn field(m: &DynamicMessage, name: &str) -> Value {
    m.get_field_by_name(name).expect("set").into_owned()
}

#[test]
fn keys_map_to_fields_with_the_underscore_prefix() {
    let m = built(
        "BulkResponse",
        &json!({"took": 3, "errors": true, "ingest_took": 1, "items": [
            {"delete": {"_index": "a", "_id": "9", "status": 404, "_shards": {"total": 1, "successful": 1, "failed": 0}, "forced_refresh": true}}
        ]}),
    )
    .expect("maps");
    assert_eq!(field(&m, "took"), Value::I64(3));
    assert_eq!(field(&m, "errors"), Value::Bool(true));
    assert_eq!(field(&m, "ingest_took"), Value::I64(1));
    let Value::List(items) = field(&m, "items") else {
        panic!("a list")
    };
    assert_eq!(items.len(), 1);
    let Value::Message(item) = &items[0] else {
        panic!("a message")
    };
    let Value::Message(del) = field(item, "delete") else {
        panic!("a message")
    };
    // ALLOC: a test value, a few bytes.
    assert_eq!(field(&del, "x_index"), Value::String("a".to_owned()));
    assert_eq!(field(&del, "status"), Value::I32(404));
    assert_eq!(field(&del, "forced_refresh"), Value::Bool(true));
}

#[test]
fn nulls_are_skipped_and_gaps_are_internal() {
    let m = built(
        "BulkResponse",
        &json!({"took": 1, "errors": false, "ingest_took": null, "items": []}),
    )
    .expect("maps");
    assert!(!m.has_field_by_name("ingest_took"));
    for (name, json, what) in [
        (
            "BulkResponse",
            json!({"surprise": 1}),
            "BulkResponse.surprise",
        ),
        ("BulkResponse", json!([]), "BulkResponse"),
        ("BulkResponse", json!({"took": "x"}), "BulkResponse.took"),
        ("BulkResponse", json!({"took": 1.5}), "BulkResponse.took"),
        ("BulkResponse", json!({"items": {}}), "BulkResponse.items"),
        (
            "ResponseItem",
            json!({"status": 4_000_000_000i64}),
            "ResponseItem.status",
        ),
        ("ResponseItem", json!({"_id": 1}), "ResponseItem._id"),
        (
            "ResponseItem",
            json!({"forced_refresh": "yes"}),
            "ResponseItem.forced_refresh",
        ),
    ] {
        let err = built(name, &json).expect_err(what);
        assert_eq!(err.code, INTERNAL, "{what}");
        assert!(err.message.contains(what), "{what}: {}", err.message);
    }
}

#[test]
fn an_error_cause_keeps_its_extra_keys_as_metadata() {
    let m = built(
        "ErrorCause",
        &json!({"type": "t", "reason": "r", "index": "a", "shard": 2, "caused_by": {"type": "c"},
                "root_cause": [{"type": "x"}], "extra": {"k": [1, 2.5, "s", true, null, {"n": 1}]}}),
    )
    .expect("maps");
    // ALLOC: a test value, a few bytes.
    assert_eq!(field(&m, "type"), Value::String("t".to_owned()));
    let Value::Message(meta) = field(&m, "metadata") else {
        panic!("a message")
    };
    let Value::Map(fields) = field(&meta, "fields") else {
        panic!("a map")
    };
    assert_eq!(fields.len(), 3, "index, shard and extra");
    assert!(m.has_field_by_name("caused_by"));
    let Value::List(roots) = field(&m, "root_cause") else {
        panic!("a list")
    };
    assert_eq!(roots.len(), 1);
}

#[test]
fn a_search_answer_maps_its_wrapped_values() {
    let answer = json!({
        "took": 2, "timed_out": false, "pit_id": "p",
        "_shards": {"total": 1, "successful": 1, "skipped": 0, "failed": 0},
        "hits": {"total": {"value": 2, "relation": "gte"}, "max_score": 1.5, "hits": [
            {"_index": "a", "_id": "1", "_score": 1.5, "_source": {"n": 1}, "sort": [1, "x", true, null, 2.5]},
            {"_index": "a", "_id": "2", "_score": null}
        ]}
    });
    let m = built("SearchResponse", &answer).expect("maps");
    // ALLOC: a test value, a few bytes.
    assert_eq!(field(&m, "pit_id"), Value::String("p".to_owned()));
    let Value::Message(hits) = field(&m, "hits") else {
        panic!("a message")
    };
    let Value::Message(total) = field(&hits, "total") else {
        panic!("a message")
    };
    let Value::Message(th) = field(&total, "total_hits") else {
        panic!("a message")
    };
    assert_eq!(field(&th, "value"), Value::I64(2));
    assert_eq!(field(&th, "relation"), Value::EnumNumber(2));
    let Value::Message(max) = field(&hits, "max_score") else {
        panic!("a message")
    };
    assert_eq!(field(&max, "float"), Value::F32(1.5));
    let Value::List(list) = field(&hits, "hits") else {
        panic!("a list")
    };
    let Value::Message(first) = &list[0] else {
        panic!("a message")
    };
    assert_eq!(
        field(first, "x_source"),
        // ALLOC: a test value, a few bytes.
        Value::Bytes(br#"{"n":1}"#.to_vec().into())
    );
    let Value::Message(score) = field(first, "x_score") else {
        panic!("a message")
    };
    assert_eq!(field(&score, "double"), Value::F64(1.5));
    let Value::List(sort) = field(first, "sort") else {
        panic!("a list")
    };
    assert_eq!(sort.len(), 5);
    let Value::Message(second) = &list[1] else {
        panic!("a message")
    };
    let Value::Message(null_score) = field(second, "x_score") else {
        panic!("a message")
    };
    assert_eq!(field(&null_score, "null_value"), Value::EnumNumber(1));
}

#[test]
fn a_total_that_is_a_plain_number_and_a_null_max_score_map() {
    let m = built(
        "HitsMetadata",
        &json!({"total": 7, "max_score": null, "hits": []}),
    )
    .expect("maps");
    let Value::Message(total) = field(&m, "total") else {
        panic!("a message")
    };
    assert_eq!(field(&total, "int64"), Value::I64(7));
    let Value::Message(max) = field(&m, "max_score") else {
        panic!("a message")
    };
    assert_eq!(field(&max, "null_value"), Value::EnumNumber(1));
    for bad in [
        json!({"total": null}),
        json!({"total": "x"}),
        json!({"max_score": "x"}),
        json!({"total": {"value": 1, "relation": "huh"}}),
    ] {
        assert_eq!(
            built("HitsMetadata", &bad).err().map(|s| s.code),
            Some(INTERNAL),
            "{bad}"
        );
    }
    let score = built("HitsMetadataHitsInner", &json!({"_score": {"value": 1}}));
    assert_eq!(score.err().map(|s| s.code), Some(INTERNAL));
    let nested = built(
        "ResponseItem",
        &json!({"get": {"found": true, "fields": {"a": [1, {"b": null}]}}}),
    )
    .expect("maps");
    assert!(nested.has_field_by_name("get"));
}

#[test]
fn numbers_and_free_form_fields_keep_their_type() {
    let m = built("Explanation", &json!({"description": "d", "value": 1.5})).expect("maps");
    assert_eq!(field(&m, "value"), Value::F32(1.5));
    let m = built("LatLonGeoLocation", &json!({"lat": 2.5, "lon": 3.0})).expect("maps");
    assert_eq!(field(&m, "lat"), Value::F64(2.5));
    let m = built(
        "ResponseItem",
        &json!({"get": {"found": true, "fields": {"a": 1}}}),
    )
    .expect("maps");
    let Value::Message(get) = field(&m, "get") else {
        panic!("a message")
    };
    let Value::Message(fields) = field(&get, "fields") else {
        panic!("a message")
    };
    assert_eq!(fields.descriptor().name(), "ObjectMap");
}

#[test]
fn object_values_cover_every_json_type() {
    let map = object_map(
        &json!({"n": null, "b": true, "i": 7, "d": 0.5, "s": "x", "o": {"a": 1}, "l": [1, "two"]}),
    )
    .expect("maps");
    let Value::Map(fields) = field(&map, "fields") else {
        panic!("a map")
    };
    let kind = |k: &str| {
        // ALLOC: a test value, a few bytes.
        let Some(Value::Message(v)) = fields.get(&MapKey::String(k.to_owned())) else {
            panic!("{k}")
        };
        v.fields()
            .next()
            .expect("one field set")
            .0
            .name()
            // ALLOC: a test value, a few bytes.
            .to_owned()
    };
    assert_eq!(kind("n"), "null_value");
    assert_eq!(kind("b"), "bool");
    assert_eq!(kind("i"), "int64");
    assert_eq!(kind("d"), "double");
    assert_eq!(kind("s"), "string");
    assert_eq!(kind("o"), "object_map");
    assert_eq!(kind("l"), "list_value");
    assert_eq!(object_map(&json!(1)).err().map(|s| s.code), Some(INTERNAL));
}

#[test]
fn a_created_point_in_time_leaves_out_the_nodes_own_keys() {
    let answer = json!({"pit_id": "p", "index": "d", "keep_alive_millis": 6});
    let m = built("CreatePITResponse", &answer).expect("maps");
    // ALLOC: a test value, a few bytes.
    assert_eq!(field(&m, "pit_id"), Value::String("p".to_owned()));
    // The two keys are left out of that message only, and any other key still fails.
    assert!(built("CreatePITResponse", &json!({"surprise": 1})).is_err());
    assert!(built("SearchResponse", &json!({"index": "d"})).is_err());
    assert!(built("SearchResponse", &json!({"keep_alive_millis": 6})).is_err());
}

#[test]
fn hit_scores_are_stock_floats_widened_to_doubles() {
    // Stock 3.10 SearchHitProtoUtils.processScore passes SearchHit.getScore() (float) to setDouble.
    let hit = built(
        "HitsMetadataHitsInner",
        &json!({"_score":0.33333334,"_source":{"n":0.33333334}}),
    )
    .expect("hit");
    let Value::Message(score) = field(&hit, "x_score") else {
        panic!("score wrapper")
    };
    assert_eq!(field(&score, "double"), Value::F64(0.333_333_343_267_440_8));
    let Value::Bytes(source) = field(&hit, "x_source") else {
        panic!("source bytes")
    };
    let source: Json = serde_json::from_slice(&source).expect("source JSON");
    assert_eq!(
        source["n"],
        json!(0.33333334),
        "document numbers keep their original precision"
    );
}
