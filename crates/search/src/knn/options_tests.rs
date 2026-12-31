//! `method_parameters`, `rescore` and `expand_nested_docs` over a real shard;
//! compiled only under `#[cfg(test)]`.

use lucene_analysis::Analyzer;

use super::tests::l2;
use crate::dsl::parse_chunks;
use crate::search::{Hits, ShardError, search};

fn run(params: &str) -> Result<Hits, ShardError> {
    let shard = l2();
    let body = format!(r#"{{"query":{{"knn":{{"v":{{"vector":[1,2,3],{params}}}}}}},"size":100}}"#);
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(&shard, "kn", &source, &Analyzer::standard(None))
}

fn ids(h: &Hits) -> Vec<(i32, Option<u32>)> {
    h.hits
        .iter()
        .map(|h| (h.doc, h.score.map(f32::to_bits)))
        .collect()
}

fn reason(params: &str) -> String {
    let e = run(params).expect_err("refused");
    assert_eq!(e.status, 400);
    assert_eq!(e.failure.kind, "query_shard_exception");
    e.failure.reason
}

#[test]
fn options_the_lucene_engine_accepts_leave_the_answer_unchanged() {
    let plain = ids(&run(r#""k":3"#).expect("ok"));
    assert_eq!(plain.len(), 3);
    for extra in [
        r#""method_parameters":{"ef_search":1}"#,
        r#""method_parameters":{"ef_search":10}"#,
        r#""rescore":true"#,
        r#""rescore":{"oversample_factor":2}"#,
        r#""expand_nested_docs":false"#,
    ] {
        let got = run(&format!(r#""k":3,{extra}"#)).expect("ok");
        assert_eq!(ids(&got), plain, "{extra}");
    }
    let radial = ids(&run(r#""max_distance":1.5"#).expect("ok"));
    let got = run(r#""max_distance":1.5,"rescore":true"#).expect("ok");
    assert_eq!(ids(&got), radial);
}

#[test]
fn a_parameter_the_combination_lacks_is_a_query_shard_failure() {
    assert_eq!(
        reason(r#""k":3,"method_parameters":{"nprobes":2}"#),
        "failed to create query: Parameters not valid for [LUCENE]:[hnsw]:[k] combination: \
         [Validation Failed: 1: Unknown parameter 'nprobes' found;]"
    );
    assert_eq!(
        reason(r#""min_score":0.3,"method_parameters":{"ef_search":10}"#),
        "failed to create query: Parameters not valid for [LUCENE]:[hnsw]:[min_score] combination: \
         [Validation Failed: 1: Unknown parameter 'ef_search' found;]"
    );
    assert!(
        reason(r#""max_distance":1.5,"method_parameters":{"ef_search":10}"#)
            .contains("[max_distance]")
    );
}

#[test]
fn only_valid_implicit_lucene_effort_needs_descriptor_confirmation() {
    let shard = l2();
    let needs = |params: &str| {
        let query = super::tests::knn(params);
        let body = format!(r#"{{"query":{query}}}"#);
        let source = parse_chunks([body.as_bytes()]).expect("parses");
        super::needs_index_effort(&source, &shard.meta.mapping)
    };
    assert!(needs(r#""vector":[1,2,3],"k":3"#));
    assert!(!needs(r#""vector":[1],"k":3"#));
    assert!(!needs(
        r#""vector":[1,2,3],"k":3,"method_parameters":{"nprobes":2}"#
    ));
    assert!(!needs(
        r#""vector":[1,2,3],"k":3,"method_parameters":{"ef_search":2}"#
    ));
    assert!(!needs(r#""vector":[1,2,3],"min_score":0.4"#));
}

#[test]
fn expand_nested_docs_on_a_flat_field_fails_as_the_plugin_does() {
    assert_eq!(
        reason(r#""k":3,"expand_nested_docs":true"#),
        "failed to create query: Invalid value provided for the [expand_nested_docs] field. \
         [expand_nested_docs] is only supported with a nested field."
    );
}

#[test]
fn explicit_lucene_effort_reserves_bounded_search_memory() {
    let shard = l2();
    let bytes = |query: &str| {
        let body = format!(r#"{{"query":{query},"size":3}}"#);
        let source = parse_chunks([body.as_bytes()]).expect("parses");
        crate::search::hits_bytes(&source, &shard)
    };
    let query = |effort: i32| {
        super::tests::knn(&format!(
            r#""vector":[1,2,3],"k":3,"method_parameters":{{"ef_search":{effort}}}"#
        ))
    };
    let baseline = bytes(&super::tests::knn(r#""vector":[1,2,3],"k":3"#));
    assert_eq!(bytes(&query(1)), baseline);
    assert_eq!(bytes(&query(3)), baseline);
    let wider = bytes(&query(10));
    let all = bytes(&query(40));
    assert!(wider > baseline);
    assert!(all > wider);
    assert_eq!(bytes(&query(i32::MAX)), all);
    let hybrid = |query: &str| {
        bytes(&format!(
            r#"{{"hybrid":{{"queries":[{query},{{"match_all":{{}}}}]}}}}"#
        ))
    };
    assert_eq!(hybrid(&query(10)) - hybrid(&query(3)), wider - baseline);
}

#[test]
fn lucene_effort_improves_recall_without_widening_the_answer() {
    use lucene_codecs::field_infos::VectorSimilarityFunction;
    use oss_testkit::index::{Spec, spec_vector};

    let spec = Spec::new("kn", 1024)
        .segments_of(1024)
        .with_vectors(VectorSimilarityFunction::Euclidean)
        .with_vector_dimension(32);
    let mut shard = super::tests::shard_of(&spec);
    let query = |shard: &crate::test_shard::TestShard, vector: &[f32], effort: Option<i32>| {
        let vector = format!("{vector:?}");
        let mut parameters = format!(r#""vector":{vector},"k":1"#);
        if let Some(effort) = effort {
            parameters.push_str(&format!(r#","method_parameters":{{"ef_search":{effort}}}"#));
        }
        let knn = super::tests::knn(&parameters);
        let body = format!(r#"{{"query":{knn},"size":10}}"#);
        let source = parse_chunks([body.as_bytes()]).expect("parses");
        search(shard, "kn", &source, &Analyzer::standard(None)).expect("search")
    };

    let (doc, vector) = (0..spec.docs)
        .filter_map(|i| Some((i32::try_from(i).ok()?, spec_vector(&spec, i)?)))
        .find(|(doc, vector)| query(&shard, vector, Some(1)).hits[0].doc != *doc)
        .expect("the narrow beam misses a nearest neighbor on this graph");
    let narrow = query(&shard, &vector, Some(1));
    let wider = query(&shard, &vector, Some(1024));
    assert_eq!(wider.total, 1);
    assert_eq!(ids(&wider), [(doc, Some(1.0_f32.to_bits()))]);
    shard.meta.settings = [(
        "index.knn.algo_param.ef_search".to_owned(),
        "1024".to_owned(),
    )]
    .into();
    assert_eq!(ids(&query(&shard, &vector, None)), ids(&wider));
    assert_eq!(ids(&query(&shard, &vector, Some(1))), ids(&narrow));
    let implicit = format!(r#"{{"query":{{"knn":{{"v":{{"vector":{vector:?},"k":1}}}}}}}}"#);
    let source = parse_chunks([implicit.as_bytes()]).unwrap();
    let after_reset = crate::search::search_at_effort(
        &shard,
        "kn",
        &source,
        &Analyzer::standard(None),
        None,
        None.into(),
    )
    .unwrap();
    assert_eq!(ids(&after_reset), ids(&narrow));
    assert!(
        crate::search::hits_bytes_at_effort(&source, &shard, None.into())
            < crate::search::hits_bytes_at_effort(&source, &shard, Some(1024).into())
    );
    let explicit = super::tests::knn(&format!(
        r#""vector":{vector:?},"k":1,"method_parameters":{{"ef_search":1024}}"#
    ));
    let body = format!(r#"{{"query":{explicit},"size":10}}"#);
    let source = parse_chunks([body.as_bytes()]).unwrap();
    let legacy = crate::search::search_at_effort(
        &shard,
        "kn",
        &source,
        &Analyzer::standard(None),
        None,
        super::SearchEffort::Legacy,
    )
    .unwrap();
    assert_eq!(ids(&legacy), ids(&narrow));
    assert_eq!(
        crate::search::knn_effort_bytes_at_effort(&source, &shard, super::SearchEffort::Legacy),
        0
    );
}

#[test]
fn expanded_nested_effort_reserves_each_retained_answer() {
    let mut shard = l2();
    shard.meta.mapping = std::sync::Arc::new(
        crate::shared_mapping::SharedMapping::from_json(
            r#"{"properties":{"children":{"type":"nested","properties":{"v":{
                "type":"knn_vector","dimension":3,
                "method":{"engine":"lucene","name":"hnsw","space_type":"l2"}
            }}}}}"#,
        )
        .expect("nested mapping"),
    );
    let nested = |expand| {
        format!(
            r#"{{"nested":{{"path":"children","query":{{"knn":{{"children.v":{{
                "vector":[1,2,3],"k":1,"method_parameters":{{"ef_search":2}},
                "expand_nested_docs":{expand}
            }}}}}}}}}}"#
        )
    };
    let reserve = |query: &str| {
        let body = format!(r#"{{"query":{query}}}"#);
        let source = parse_chunks([body.as_bytes()]).expect("parses");
        crate::knn::effort_bytes(source.query.as_ref(), &shard, None.into())
    };
    let plain = reserve(&nested(false));
    let one = nested(true);
    let expanded = reserve(&one);
    assert!(expanded > plain);
    let two = reserve(&format!(r#"{{"bool":{{"should":[{one},{one}]}}}}"#));
    let docs = usize::try_from(shard.reader.max_doc()).expect("docs");
    assert!(two - expanded >= docs * (size_of::<i32>() + size_of::<f32>()));
}

#[test]
fn a_space_is_read_from_the_method_or_the_field_and_defaults_to_l2() {
    use crate::mapping::{Mapping, Space};
    let m = Mapping::from_json(
        r#"{"properties":{"a":{"type":"knn_vector","dimension":2,"method":{"engine":"lucene","space_type":"cosinesimil","parameters":{"m":8}}},
        "b":{"type":"knn_vector","dimension":2,"space_type":"innerproduct"},
        "c":{"type":"knn_vector","dimension":2},
        "d":{"type":"knn_vector","dimension":2,"method":{"name":"hnsw"}}}}"#,
    )
    .expect("mapping");
    let space = |f: &str| m.get(f).and_then(|f| f.knn).map(|k| k.space);
    assert_eq!(space("a"), Some(Space::CosineSimil));
    assert_eq!(space("b"), Some(Space::InnerProduct));
    assert_eq!(space("c"), Some(Space::L2));
    assert_eq!(space("d"), Some(Space::L2));
    assert_eq!(
        (
            Space::L2.name(),
            Space::CosineSimil.name(),
            Space::InnerProduct.name()
        ),
        ("L2", "COSINESIMIL", "INNER_PRODUCT")
    );
}

/// A `faiss` field takes `ef_search` on a radial search too, as the plugin's
/// `DefaultHnswSearchContext` does; only the Lucene engine refuses it there.
#[test]
fn a_faiss_field_takes_ef_search_on_every_kind_of_search() {
    let spec = oss_testkit::index::Spec::new("kn", 40)
        .segments_of(15)
        .with_vectors(lucene_codecs::field_infos::VectorSimilarityFunction::Euclidean);
    let mapping =
        oss_testkit::index::mapping(&spec).replace(r#""engine":"lucene""#, r#""engine":"faiss""#);
    let shard = crate::test_shard::open_with(&spec, &mapping, &[]);
    let run = |params: &str| {
        let body =
            format!(r#"{{"query":{{"knn":{{"v":{{"vector":[1,2,3],{params}}}}}}},"size":100}}"#);
        let source = parse_chunks([body.as_bytes()]).expect("parses");
        search(&shard, "kn", &source, &Analyzer::standard(None)).map(|h| ids(&h))
    };
    for plain in [r#""k":3"#, r#""max_distance":30"#, r#""min_score":0.01"#] {
        let without = run(plain).expect("searches");
        assert!(!without.is_empty(), "{plain}");
        let with = run(&format!(r#"{plain},"method_parameters":{{"ef_search":7}}"#));
        assert_eq!(with.expect("takes ef_search"), without, "{plain}");
    }
}
