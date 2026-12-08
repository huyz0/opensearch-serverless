//! The stock KnnQuery wire shape translated through the public search mapper.
use prost::Message;
use prost_reflect::DynamicMessage;
use serde_json::{Value, json};

use super::{schema, search};

fn encode(knn: Value) -> Vec<u8> {
    DynamicMessage::deserialize(
        schema::message("SearchRequest"),
        json!({"searchRequestBody":{"query":{"knn":knn}}}),
    )
    .expect("protojson")
    .encode_to_vec()
}

#[test]
fn knn_preserves_modes_filters_and_explicit_defaults() {
    let wire = encode(json!({"field":"v","vector":[1,0,0],"k":0,
        "minScore":0,"maxDistance":0,"boost":0,"expandNestedDocs":false,
        "filter":{"bool":{"mustNot":[{"term":{"field":"tag","value":{"string":"a"}}}]}},
        "rescore":{"enable":false}}));
    let mapped = search::request(&wire).expect("maps");
    let body: Value = serde_json::from_slice(&mapped.body).expect("json");
    assert_eq!(
        body,
        json!({"query":{"knn":{"v":{"vector":[1,0,0],"k":0,
        "min_score":0,"max_distance":0,"boost":0,"expand_nested_docs":false,
        "filter":{"bool":{"must_not":[{"term":{"tag":"a"}}]}},"rescore":false}}}})
    );
    for (proto, rest) in [
        (json!({"enable":true}), json!(true)),
        (json!({"context":{}}), json!({})),
        (
            json!({"context":{"oversampleFactor":2}}),
            json!({"oversample_factor":2}),
        ),
    ] {
        let mapped = search::request(&encode(json!({"field":"v","rescore":proto}))).expect("maps");
        let body: Value = serde_json::from_slice(&mapped.body).expect("json");
        assert_eq!(body["query"]["knn"]["v"]["rescore"], rest);
    }
}

#[test]
fn knn_refuses_unrepresentable_and_pending_options_by_path() {
    for (extra, code, path) in [
        (
            json!({"methodParameters":{"fields":{"ef_search":{"int32":8}}}}),
            12,
            "method_parameters",
        ),
        (json!({"xName":"q"}), 12, "x_name"),
        (json!({"filter":{"fuzzy":{}}}), 12, "filter.fuzzy"),
        (json!({"rescore":{}}), 3, "rescore"),
        (json!({"vector":["NaN"]}), 3, "finite"),
        (json!({"boost":"Infinity"}), 3, "finite"),
        (
            json!({"rescore":{"context":{"oversampleFactor":"-Infinity"}}}),
            3,
            "finite",
        ),
    ] {
        let mut knn = json!({"field":"v","vector":[1,0],"k":1});
        knn.as_object_mut()
            .expect("object")
            .extend(extra.as_object().expect("object").clone());
        let error = search::request(&encode(knn)).err().expect("refused");
        assert_eq!(error.code, code, "{}", error.message);
        assert!(error.message.contains(path), "{}", error.message);
    }
    for knn in [json!({}), json!({"field":""})] {
        let error = search::request(&encode(knn)).err().expect("missing field");
        assert_eq!(error.code, 3);
        assert!(error.message.contains("knn.field"));
    }
}

#[test]
fn knn_streaming_is_refused_at_any_query_position() {
    for query in [
        json!({"knn":{"field":"v","vector":[1],"k":1}}),
        json!({"bool":{"should":[{"bool":{"filter":[{"knn":{"field":"v","vector":[1],"k":1}}]}}]}}),
    ] {
        let msg = DynamicMessage::deserialize(
            schema::message("SearchRequest"),
            json!({"searchRequestBody":{"query":query}}),
        )
        .expect("protojson");
        let error = search::stream_request(&msg.encode_to_vec())
            .err()
            .expect("refused");
        assert_eq!(error.code, 12);
        assert!(error.message.contains("query.knn"));
    }
    assert!(!super::knn::contains_knn(&json!({"term":{"knn":"value"}})));
}
