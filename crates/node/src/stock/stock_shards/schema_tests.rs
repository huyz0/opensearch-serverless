//! A stock copy writing by its index's settings, compiled only under
//! `#[cfg(test)]`.

use oss_stock_engine::engine::Schema;
use oss_transport::actions::search_shard::Value;
use oss_transport::actions::write::{BulkOperation, BulkRequest};
use oss_writer::index::knn::StoredFieldsCodec;

use super::super::super::data_plane::{Engine, INDEX};
use super::super::search::tests::{Member, hits, member, state, term};
use super::schema_of;

const WHOLE: &str = r#"{"_doc":{"properties":{"t":{"type":"text","analyzer":"whole"},"v":{"type":"knn_vector","dimension":2}}}}"#;

const ANALYSIS: [(&str, &str); 2] = [
    ("index.analysis.analyzer.whole.tokenizer", "keyword"),
    ("index.analysis.analyzer.whole.filter", "lowercase"),
];

fn write(member: &Member, id: &str, source: &str) {
    let answer = Engine::bulk(
        member.stock.as_ref(),
        BulkRequest {
            index: INDEX.into(),
            shard: 0,
            operations: vec![BulkOperation {
                id: id.into(),
                source: source.to_owned().into(),
                if_seq_no: -2,
                ..BulkOperation::default()
            }],
            ..BulkRequest::default()
        },
    )
    .unwrap();
    assert!(
        answer.outcomes.iter().all(|o| o.failure.is_none()),
        "{:?}",
        answer.outcomes
    );
}

fn schema(settings: &[(&str, &str)]) -> Schema {
    let state = state(WHOLE, settings);
    schema_of(state.metadata.indices.get(INDEX).unwrap()).unwrap()
}

#[test]
fn a_copy_indexes_text_with_the_analyzers_its_index_defines() {
    let member = member("schema-analysis", state(WHOLE, &ANALYSIS));
    write(&member, "a", r#"{"t":"Hello World","v":[1.0,2.0]}"#);
    let text = |t: &str| hits(&member, term("t", Value::Str(t.into())));
    assert_eq!(text("hello world"), (1, vec!["a".to_owned()]));
    assert_eq!(
        text("hello").0,
        0,
        "not split as the standard analyzer does"
    );
}

#[test]
fn the_schema_reads_the_indexs_codec_vector_mode_and_analyzers() {
    let unset = schema(&ANALYSIS);
    assert_eq!(unset.format.stored_fields, StoredFieldsCodec::Default);
    assert!(
        !unset.format.index_knn,
        "exact-only vectors unless index.knn is true"
    );
    let names: Vec<&str> = unset.analysis.as_deref().unwrap().names().collect();
    assert_eq!(names, ["whole"]);
    let vector = unset
        .mapping
        .leaves()
        .into_iter()
        .find(|(n, _)| n == "v")
        .unwrap()
        .1
        .clone();
    assert!(vector.uses_exact_knn_values(false));
    let set = schema(&[
        ANALYSIS[0],
        ANALYSIS[1],
        ("index.knn", "true"),
        ("index.codec", "best_compression"),
    ]);
    assert_eq!(set.format.stored_fields, StoredFieldsCodec::BestCompression);
    assert!(set.format.index_knn);
    assert!(
        schema(&[]).analysis.is_none(),
        "no analysis settings, no registry"
    );
}

#[test]
fn analysis_that_does_not_build_is_refused_named() {
    let state = state(
        WHOLE,
        &[("index.analysis.analyzer.whole.tokenizer", "no_such")],
    );
    let refused = schema_of(state.metadata.indices.get(INDEX).unwrap()).unwrap_err();
    assert!(refused.contains("no_such"), "{refused}");
}

#[test]
fn analysis_listed_as_java_stores_it_builds() {
    use oss_stock_cluster_state::SettingValue;
    let state = state(WHOLE, &[ANALYSIS[0]]);
    let mut index =
        std::sync::Arc::unwrap_or_clone(state.metadata.indices.get(INDEX).unwrap().clone());
    index.settings.0.insert(
        ANALYSIS[1].0.into(),
        SettingValue::List(vec!["lowercase".into(), "asciifolding".into()]),
    );
    let schema = schema_of(&index).unwrap();
    let names: Vec<&str> = schema.analysis.as_deref().unwrap().names().collect();
    assert_eq!(names, ["whole"]);
}

#[test]
fn an_index_s_ngram_diff_widens_the_grams_its_analyzers_build() {
    let grams = [
        ("index.analysis.analyzer.whole.tokenizer", "grams"),
        ("index.analysis.tokenizer.grams.type", "ngram"),
        ("index.analysis.tokenizer.grams.min_gram", "2"),
        ("index.analysis.tokenizer.grams.max_gram", "4"),
    ];
    let refused = schema_of(state(WHOLE, &grams).metadata.indices.get(INDEX).unwrap());
    assert!(refused.unwrap_err().contains("index.max_ngram_diff"));
    let mut widened = grams.to_vec();
    widened.push(("index.max_ngram_diff", "2"));
    let state = state(WHOLE, &widened);
    let schema = schema_of(state.metadata.indices.get(INDEX).unwrap()).unwrap();
    let terms = schema
        .analysis
        .as_deref()
        .unwrap()
        .get("whole")
        .unwrap()
        .analyze("abcd");
    assert_eq!(terms.len(), 3 + 2 + 1);
}

#[test]
fn the_build_threshold_reads_as_the_k_nn_plugin_bounds_it() {
    use super::faiss_build_threshold as read;
    const VECTORS: &str = r#"{"_doc":{"properties":{"v":{"type":"knn_vector","dimension":2}}}}"#;
    let threshold = |settings: &[(&str, &str)]| {
        let state = state(VECTORS, settings);
        let index = state.metadata.indices.get(INDEX).unwrap();
        schema_of(index).unwrap().format.stock_faiss_build_threshold
    };
    assert_eq!(threshold(&[]), 0);
    assert_eq!(threshold(&[(super::APPROXIMATE_THRESHOLD, "-1")]), -1);
    assert_eq!(read(None), 0);
    assert_eq!(read(Some(" 500 ")), 500);
    assert_eq!(read(Some("-1")), -1);
    assert_eq!(read(Some(&(i32::MAX - 2).to_string())), i32::MAX - 2);
    for refused in ["-2", "2147483646", "lots", ""] {
        assert_eq!(read(Some(refused)), 0, "{refused}");
    }
}
