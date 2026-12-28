//! Stored Faiss-labelled native graphs retain validation and rendering;
//! fresh admission refuses that implementation contract. Stock-invalid shapes
//! retain their recorded validation errors from `fixtures/compat/knn-options`.

use oss_doc::mapping::{Mapping, ParseOptions};

const ON: ParseOptions = ParseOptions {
    faiss_hnsw: false,
    knn: Some(true),
    knn_models: false,
    nested: false,
    geo: false,
    percolator: false,
    wildcard: false,
    custom_analyzers: false,
};

fn parse(extra: &str, dimension: u32) -> Result<Mapping, oss_doc::mapping::MappingError> {
    let text = format!(
        r#"{{"properties":{{"v":{{"type":"knn_vector","dimension":{dimension}{extra}}}}}}}"#
    );
    Mapping::parse_with(text.as_bytes(), ON)
}

fn faiss(params: &str) -> String {
    format!(r#","method":{{"name":"hnsw","engine":"faiss","space_type":"l2"{params}}}"#)
}

fn stored(extra: &str, dimension: u32) -> Mapping {
    let text = format!(
        r#"{{"properties":{{"v":{{"type":"knn_vector","dimension":{dimension}{extra}}}}}}}"#
    );
    Mapping::from_descriptor(Some(&text)).unwrap()
}

fn reason(extra: &str) -> String {
    parse(extra, 3).unwrap_err().reason
}

#[test]
fn stored_faiss_hnsw_keeps_its_engine_while_new_admission_refuses() {
    let error = parse(&faiss(""), 3).unwrap_err();
    assert!(error.is_unsupported());
    assert!(error.reason.contains("native Faiss graph storage"));
    let m = stored(&faiss(""), 3).to_json();
    assert_eq!(
        m,
        r#"{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"engine":"faiss","space_type":"l2","name":"hnsw","parameters":{}}}}}"#
    );
    assert_eq!(Mapping::from_descriptor(Some(&m)).unwrap().to_json(), m);
}

#[test]
fn stored_faiss_parameters_are_written_in_the_plugins_order() {
    let p = r#","parameters":{"m":8,"ef_construction":100,"ef_search":50}"#;
    assert_eq!(
        stored(&faiss(p), 3).to_json(),
        r#"{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"engine":"faiss","space_type":"l2","name":"hnsw","parameters":{"ef_search":50,"ef_construction":100,"m":8}}}}}"#
    );
}

#[test]
fn the_stored_flat_encoder_is_written_with_empty_parameters() {
    let p = r#","parameters":{"encoder":{"name":"flat"}}"#;
    let m = stored(&faiss(p), 3).to_json();
    assert!(
        m.contains(r#""parameters":{"encoder":{"name":"flat","parameters":{}}}"#),
        "{m}"
    );
}

#[test]
fn faiss_refusals_carry_the_stock_messages() {
    let spaces = |s: &str| {
        reason(&format!(
            r#","method":{{"name":"hnsw","engine":"faiss","space_type":"{s}"}}"#
        ))
    };
    assert!(
        spaces("l1").ends_with(
            r#"Validation Failed: 1: "hnsw" with "faiss" configuration does not support space type: "l1".;"#
        )
    );
    assert!(spaces("linf").contains(r#"space type: "linf""#));
    let enc = |e: &str| reason(&faiss(&format!(r#","parameters":{{"encoder":{e}}}"#)));
    let bits = "Parameter [bits] is required for encoder [sq] on indices created with version 3.6.0 or later. Supported values: [2, 1, 16, 4];";
    assert!(enc(r#"{"name":"sq","parameters":{"type":"fp16"}}"#).ends_with(bits));
    assert!(
        enc(r#"{"name":"pq","parameters":{"m":1,"code_size":8}}"#)
            .ends_with(r#"Validation Failed: 1: "method" requires training.;"#)
    );
    assert!(
        reason(&faiss(r#","parameters":{"nope":1}"#)).ends_with("Unknown parameter 'nope' found;")
    );
    assert!(
        reason(&faiss(r#","parameters":{"m":0}"#))
            .ends_with("parameter validation failed for Integer parameter [m].;")
    );
    assert!(
        reason(&faiss(r#","parameters":{"m":"x"}"#))
            .ends_with("value is not an instance of Integer for Integer parameter [m].;")
    );
    let ivf = reason(
        r#","method":{"name":"ivf","engine":"faiss","space_type":"l2","parameters":{"nlist":4}}"#,
    );
    assert!(
        ivf.ends_with(r#"Validation Failed: 1: "method" requires training.;"#),
        "{ivf}"
    );
}

#[test]
fn stored_faiss_keeps_large_m_and_the_16000_dimension_limit() {
    let large_m = stored(&faiss(r#","parameters":{"m":100000}"#), 3);
    assert!(large_m.to_json().contains(r#""m":100000"#));
    let largest = stored(&faiss(""), 16_000);
    assert!(largest.to_json().contains(r#""dimension":16000"#));
    assert!(
        parse(&faiss(""), 16_001).unwrap_err().reason.ends_with(
            "Dimension value cannot be greater than 16000 for vector with engine: faiss;"
        )
    );
}

#[test]
fn nmslib_is_refused_for_a_new_index_as_the_stock_plugin_refuses_it() {
    let r = reason(r#","method":{"name":"hnsw","engine":"nmslib","space_type":"l2"}"#);
    assert_eq!(
        r,
        "Failed to parse mapping [_doc]: nmslib engine is deprecated in OpenSearch  and cannot be used for new index creation in OpenSearch from  3.0.0."
    );
}

#[test]
fn lucene_still_refuses_ef_search() {
    let r = reason(
        r#","method":{"name":"hnsw","engine":"lucene","space_type":"l2","parameters":{"ef_search":10}}"#,
    );
    assert!(r.ends_with("Unknown parameter 'ef_search' found;"), "{r}");
}
