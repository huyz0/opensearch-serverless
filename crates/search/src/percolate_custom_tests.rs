//! The documents given to a `percolate` query are indexed with the analyzers
//! the index defines, as its stored queries are. Compiled only under
//! `#[cfg(test)]`.

use std::sync::Arc;

use lucene_analysis::Analyzer;
use oss_doc::lucene::custom::Registry;

use crate::lucene_query::{QueryContext, to_lucene};

const MAPPING: &str = r#"{"properties":{"t":{"type":"text","analyzer":"folding"}}}"#;

fn registry() -> Arc<Registry> {
    let settings = |k: &str, v: &str| (k.to_owned(), vec![v.to_owned()]);
    Arc::new(
        Registry::from_settings(&[
            settings("index.analysis.analyzer.folding.tokenizer", "whitespace"),
            settings("index.analysis.analyzer.folding.filter", "lowercase"),
        ])
        .expect("registry"),
    )
}

#[test]
fn a_given_document_is_indexed_with_the_index_s_analyzers() {
    let registry = registry();
    let doc_mapping = oss_doc::mapping::Mapping::from_descriptor(Some(MAPPING)).expect("mapping");
    let mapping = crate::mapping::Mapping::from_json_pinned(MAPPING, &["folding".to_owned()])
        .expect("mapping");
    let analyzer = Analyzer::standard(None);
    let cx = QueryContext {
        mapping: &mapping,
        analyzer: &analyzer,
        max_doc: 1,
        knn: None,
        pinned: None,
        custom: Some(&registry),
        now_millis: Some(1_700_000_000_000),
        shard: None,
        volatile: None,
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    let documents = [r#"{"t":"Cafe BAR"}"#.to_owned()];
    // Without them the field cannot be indexed.
    assert!(crate::percolate::index_documents(&doc_mapping, &documents, (&cx, None)).is_err());
    let given = crate::percolate::index_documents(
        &doc_mapping,
        &documents,
        (&cx, Some(Arc::clone(&registry))),
    )
    .expect("indexes");
    let stored = |q: &str| {
        let parsed = crate::percolate::parse_stored(q).expect("parses");
        let built = to_lucene(&parsed, &cx).expect("builds");
        crate::percolate::best_score(&given, built, &mapping)
            .expect("runs")
            .is_some()
    };
    assert!(stored(r#"{"match":{"t":"bar"}}"#));
    assert!(stored(r#"{"match":{"t":"CAFE"}}"#));
    assert!(!stored(r#"{"match":{"t":"other"}}"#));
}
