//! The field mode over the builders that resolve one field. Compiled only
//! under `#[cfg(test)]`.

use std::sync::atomic::{AtomicBool, Ordering};

use lucene_analysis::Analyzer;

use super::Unmapped;
use crate::dsl::{Query, Recorder, SearchSource};
use crate::lucene_query::{QueryContext, to_lucene};
use crate::mapping::Mapping;

fn query(json: &str) -> Query {
    let body = format!("{{\"query\":{json}}}");
    let mut rec = Recorder::new(1 << 20);
    let mut t = oss_rest::json::Tokenizer::new(oss_rest::json::Limits::default());
    t.feed(body.as_bytes(), &mut rec).expect("feed");
    t.finish(&mut rec).expect("finish");
    SearchSource::parse(&rec)
        .expect("parse")
        .query
        .expect("query")
}

/// The build of `json` under `mode`: the failure's reason, else whether it
/// marked the build volatile.
fn build(json: &str, mode: Unmapped) -> Result<bool, String> {
    let mapping = Mapping::from_json(
        r#"{"properties":{"t":{"type":"text"},"k":{"type":"keyword"},"n":{"type":"long"}}}"#,
    )
    .expect("mapping");
    let analyzer = Analyzer::standard(None);
    let volatile = AtomicBool::new(false);
    let cx = QueryContext {
        mapping: &mapping,
        analyzer: &analyzer,
        max_doc: 0,
        knn: None,
        pinned: None,
        custom: None,
        now_millis: None,
        shard: None,
        volatile: Some(&volatile),
        unmapped: mode,
    };
    to_lucene(&query(json), &cx)
        .map(|_| volatile.load(Ordering::Relaxed))
        .map_err(|f| f.reason)
}

const MISSING: &str = "No field mapping can be found for the field with name [missing]";

#[test]
fn each_builder_that_resolves_a_field_refuses_a_missing_one() {
    for q in [
        r#"{"term":{"missing":"x"}}"#,
        r#"{"terms":{"missing":["x"]}}"#,
        r#"{"range":{"missing":{"gte":1}}}"#,
        r#"{"match":{"missing":"x"}}"#,
        r#"{"match_phrase":{"missing":"x y"}}"#,
        r#"{"prefix":{"missing":"x"}}"#,
        r#"{"multi_match":{"query":"x","fields":["t","missing"]}}"#,
        r#"{"span_term":{"missing":"x"}}"#,
        r#"{"intervals":{"missing":{"match":{"query":"x"}}}}"#,
        r#"{"intervals":{"t":{"match":{"query":"x","use_field":"missing"}}}}"#,
        r#"{"combined_fields":{"query":"x","fields":["t","missing"]}}"#,
        r#"{"more_like_this":{"fields":["missing"],"like":"x","min_term_freq":1,"min_doc_freq":1}}"#,
        r#"{"terms_set":{"k":{"terms":["x"],"minimum_should_match_field":"missing"}}}"#,
        r#"{"multi_match":{"query":"x","fields":["t","missing"],"type":"cross_fields"}}"#,
        r#"{"rank_feature":{"field":"missing"}}"#,
        r#"{"distance_feature":{"field":"missing","origin":"2020-01-01","pivot":"1d"}}"#,
        r#"{"common":{"missing":{"query":"x"}}}"#,
        r#"{"field_masking_span":{"query":{"span_term":{"t":"x"}},"field":"missing"}}"#,
        r#"{"span_near":{"clauses":[{"span_term":{"t":"x"}},{"span_gap":{"missing":1}}],"slop":0}}"#,
        r#"{"geo_distance":{"distance":"1km","missing":[0,0],"ignore_unmapped":true}}"#,
        r#"{"geo_bounding_box":{"missing":{"top_left":[0,1],"bottom_right":[1,0]},"ignore_unmapped":true}}"#,
        r#"{"geo_polygon":{"missing":{"points":[[0,0],[0,1],[1,0]]},"ignore_unmapped":true}}"#,
        r#"{"geo_shape":{"missing":{"shape":{"type":"point","coordinates":[0,0]}},"ignore_unmapped":true}}"#,
        r#"{"exists":{"field":"missing"}}"#,
        r#"{"query_string":{"query":"missing:*"}}"#,
        r#"{"function_score":{"functions":[{"gauss":{"missing":{"origin":0,"scale":1}}}]}}"#,
        r#"{"knn":{"missing":{"vector":[1,2],"min_score":0.5,"ignore_unmapped":true}}}"#,
    ] {
        assert_eq!(build(q, Unmapped::Refuse), Err(MISSING.to_owned()), "{q}");
        assert!(
            build(q, Unmapped::Lenient) != Err(MISSING.to_owned()),
            "{q}"
        );
    }
}

#[test]
fn lookups_java_resolves_leniently_stay_lenient() {
    for q in [
        r#"{"exists":{"field":"mi*"}}"#,
        r#"{"multi_match":{"query":"x","fields":["mi*"]}}"#,
        r#"{"term":{"k":"x"}}"#,
        // Metadata fields resolve without a mapping.
        r#"{"term":{"_id":"1"}}"#,
        r#"{"terms":{"_index":["queries"]}}"#,
        r#"{"range":{"_seq_no":{"gte":0}}}"#,
        r#"{"exists":{"field":"_routing"}}"#,
    ] {
        assert_eq!(
            build(q, Unmapped::Refuse),
            build(q, Unmapped::Lenient),
            "{q}"
        );
        assert_eq!(
            build(q, Unmapped::AsText),
            build(q, Unmapped::Lenient),
            "{q}"
        );
    }
    assert_eq!(
        build(r#"{"exists":{"field":"mi*"}}"#, Unmapped::Refuse),
        Ok(false)
    );
}

#[test]
fn as_text_reads_a_missing_field_as_text_and_marks_the_build() {
    for q in [
        r#"{"term":{"missing":"x"}}"#,
        r#"{"match":{"missing":"x y"}}"#,
        r#"{"match_phrase":{"missing":"x y"}}"#,
        r#"{"span_term":{"missing":"x"}}"#,
        r#"{"exists":{"field":"missing"}}"#,
        r#"{"common":{"missing":{"query":"x"}}}"#,
    ] {
        assert_eq!(build(q, Unmapped::AsText), Ok(true), "{q}");
        assert_eq!(build(q, Unmapped::Lenient), Ok(false), "{q}");
    }
    // `cross_fields` keeps the field it reads as text.
    let built = |mode| {
        let mapping = Mapping::from_json(r#"{"properties":{"t":{"type":"text"}}}"#).expect("m");
        let analyzer = Analyzer::standard(None);
        let cx = QueryContext {
            mapping: &mapping,
            analyzer: &analyzer,
            max_doc: 0,
            knn: None,
            pinned: None,
            custom: None,
            now_millis: None,
            shard: None,
            volatile: None,
            unmapped: mode,
        };
        let q = r#"{"multi_match":{"query":"x","fields":["t","missing"],"type":"cross_fields"}}"#;
        format!("{:?}", to_lucene(&query(q), &cx).expect("built"))
    };
    assert!(built(Unmapped::AsText).contains("missing"));
    assert!(!built(Unmapped::Lenient).contains("missing"));
    // A mapped field leaves the build unmarked.
    assert_eq!(build(r#"{"term":{"k":"x"}}"#, Unmapped::AsText), Ok(false));
    // As text, a range is whatever a mapped text field's range is.
    assert_eq!(
        build(r#"{"range":{"missing":{"gte":1}}}"#, Unmapped::AsText)
            .map(|_| ())
            .map_err(|e| e.replace("[missing]", "[t]")),
        build(r#"{"range":{"t":{"gte":1}}}"#, Unmapped::AsText).map(|_| ())
    );
}

#[test]
fn the_setting_reads_the_index_settings() {
    use std::collections::BTreeMap;
    let of = |v: Option<&str>| {
        let mut m = BTreeMap::new();
        if let Some(v) = v {
            m.insert(super::MAP_UNMAPPED_AS_TEXT.to_owned(), v.to_owned());
        }
        super::maps_unmapped_as_text(&m)
    };
    assert!(!of(None));
    assert!(!of(Some("")));
    assert!(!of(Some("nope")));
    assert!(!of(Some("false")));
    assert!(of(Some("true")));
}

/// The build of `json` over a mapping with objects, under `mode`: the
/// built query's debug form, else the failure's reason.
fn over_objects(json: &str, mode: Unmapped) -> Result<String, String> {
    let mapping = Mapping::from_json(
        r#"{"properties":{"t":{"type":"text"},"o":{"type":"object","properties":{"a":{"type":"keyword"}}},"e":{"type":"object"},"off":{"type":"object","enabled":false}}}"#,
    )
    .expect("mapping");
    let analyzer = Analyzer::standard(None);
    let cx = QueryContext {
        mapping: &mapping,
        analyzer: &analyzer,
        max_doc: 0,
        knn: None,
        pinned: None,
        custom: None,
        now_millis: None,
        shard: None,
        volatile: None,
        unmapped: mode,
    };
    to_lucene(&query(json), &cx)
        .map(|c| format!("{c:?}"))
        .map_err(|f| f.reason)
}

#[test]
fn radial_knn_reads_a_missing_field_as_text_before_ignore_unmapped() {
    // `fieldMapper` gives a text field, so `ignore_unmapped` does not apply
    // and the field is no vector.
    let q = r#"{"knn":{"missing":{"vector":[1,2],"min_score":0.5,"ignore_unmapped":true}}}"#;
    assert_eq!(
        build(q, Unmapped::AsText),
        Err("Field 'missing' is not knn_vector type.".to_owned())
    );
    assert_eq!(build(q, Unmapped::Lenient), Ok(false));
}

#[test]
fn exists_on_an_object_of_no_fields_matches_nothing_in_every_mode() {
    for mode in [Unmapped::Lenient, Unmapped::Refuse, Unmapped::AsText] {
        for name in ["e", "off"] {
            let built = over_objects(&format!(r#"{{"exists":{{"field":"{name}"}}}}"#), mode)
                .unwrap_or_else(|e| panic!("{name} {mode:?}: {e}"));
            assert!(!built.contains("Exists("), "{name} {mode:?}: {built}");
        }
        // An object typed explicitly reads its sub-fields.
        let built = over_objects(r#"{"exists":{"field":"o"}}"#, mode).expect("o");
        assert!(built.contains("o.a"), "{mode:?}: {built}");
        // Its name is no field: a term on it matches nothing where Java
        // reads unmapped names leniently.
        if mode == Unmapped::Lenient {
            let term = over_objects(r#"{"term":{"o":"x"}}"#, mode).expect("term");
            assert!(term.contains("MatchNoDocs"), "{term}");
        }
    }
}

#[test]
fn the_source_field_is_not_searchable() {
    for q in [
        r#"{"term":{"_source":"x"}}"#,
        r#"{"terms":{"_source":["x"]}}"#,
        r#"{"exists":{"field":"_source"}}"#,
    ] {
        for mode in [Unmapped::Lenient, Unmapped::Refuse, Unmapped::AsText] {
            assert_eq!(
                build(q, mode),
                Err("The _source field is not searchable".to_owned()),
                "{q} {mode:?}"
            );
        }
    }
}
