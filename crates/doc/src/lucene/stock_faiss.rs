//! A stock index's faiss HNSW field written as the stock k-NN plugin writes
//! it: `NativeEngines990KnnVectorsFormat`, whose segments hold a native
//! faiss index a field (`<segment>_165_<field>.faiss`), and the `FieldInfo`
//! attributes its `FaissFieldStrategy` puts on the field. A Java copy that
//! recovers a Rust copy's files then searches them through faiss, as its own.
//!
//! Only float vectors on HNSW with the `flat` encoder, no model, no `mode`
//! and no `compression_level`, in `l2`, `cosinesimil` or `innerproduct`.
//! Java writes native files for more faiss fields (byte, binary, model,
//! `mode` and `compression_level` ones); those keep the Lucene HNSW graph
//! here, which a Java copy searches exactly.

use lucene_codecs::field_infos::VectorSimilarityFunction;

use super::fields::VectorSpec;
use crate::mapping::json::{Json, write_str};
use crate::mapping::{Leaf, Value};

/// The k-NN plugin's `ef_search` for an index created on 3.x when the
/// method names none (`IndexHyperParametersUtil.getHNSWEFSearchValue`).
const DEFAULT_EF_SEARCH: i32 = 100;

/// The `ef_search` a stock faiss HNSW field records in its index, or `None`
/// for a field that keeps the Lucene HNSW graph.
pub(super) fn ef_search(leaf: &Leaf) -> Option<i32> {
    // An unset parameter is kept as null, an unset `space_type` as `undefined`.
    let text = |key| {
        leaf.get(key)
            .and_then(Value::text)
            .filter(|t| *t != "undefined")
    };
    if text("model_id").is_some()
        || text("mode").is_some()
        || text("compression_level").is_some()
        || text("data_type").is_some_and(|t| !t.eq_ignore_ascii_case("float"))
    {
        return None;
    }
    let (space, ef_search) = match leaf.get("method") {
        // No method: the plugin's default, faiss HNSW in the field's space.
        None | Some(Value::Null) => (text("space_type").unwrap_or("l2"), DEFAULT_EF_SEARCH),
        Some(Value::Method(method)) => {
            let faiss = method.engine.as_deref().is_none_or(|e| e == "faiss");
            let flat = method
                .params
                .as_ref()
                .and_then(|p| p.iter().find(|(k, _)| k == "encoder"))
                .is_none_or(|(_, encoder)| flat_encoder(encoder));
            if !faiss || method.name != "hnsw" || !flat {
                return None;
            }
            (
                method
                    .space
                    .as_deref()
                    .or(text("space_type"))
                    .unwrap_or("l2"),
                method.int_param("ef_search").unwrap_or(DEFAULT_EF_SEARCH),
            )
        }
        Some(_) => return None,
    };
    matches!(space, "l2" | "cosinesimil" | "innerproduct").then_some(ef_search)
}

/// An `encoder` that changes nothing: `flat` with no parameters.
fn flat_encoder(encoder: &Json) -> bool {
    let named_flat = matches!(encoder.get("name"), Some(Json::Str(n)) if n == "flat");
    let no_params = match encoder.get("parameters") {
        None | Some(Json::Null) => true,
        Some(Json::Obj(members)) => members.is_empty(),
        Some(_) => false,
    };
    named_flat && no_params
}

/// The `FieldInfo` attributes Java's `FaissFieldStrategy` gives the field,
/// in key order: `data_type`, `dimension`, `engine`, `knn_field`,
/// `parameters` (the method's library parameters as JSON, the space faiss
/// searches in: inner product for cosine) and `spaceType`.
pub(super) fn attributes(v: &VectorSpec, ef_search: i32) -> Vec<(String, String)> {
    let (space, library_space) = match v.similarity {
        VectorSimilarityFunction::Cosine => ("cosinesimil", "innerproduct"),
        VectorSimilarityFunction::MaximumInnerProduct => ("innerproduct", "innerproduct"),
        _ => ("l2", "l2"),
    };
    // ALLOC: one JSON text a stock faiss field, as its slot is registered.
    let mut parameters = String::with_capacity(192);
    parameters.push_str("{\"index_description\":");
    write_str(&mut parameters, &format!("HNSW{},Flat", v.m));
    parameters.push_str(",\"spaceType\":");
    write_str(&mut parameters, library_space);
    parameters.push_str(&format!(
        ",\"name\":\"hnsw\",\"data_type\":\"float\",\"parameters\":{{\"ef_search\":{ef_search},\"ef_construction\":{},\"m\":{},\"encoder\":{{\"name\":\"flat\",\"parameters\":{{}}}}}}}}",
        v.beam_width, v.m
    ));
    // ALLOC: six attributes a stock faiss field, as its slot is registered.
    vec![
        ("data_type".to_owned(), "float".to_owned()),
        ("dimension".to_owned(), v.dimension.to_string()),
        ("engine".to_owned(), "faiss".to_owned()),
        ("knn_field".to_owned(), "true".to_owned()),
        ("parameters".to_owned(), parameters),
        ("spaceType".to_owned(), space.to_owned()),
    ]
}

#[cfg(test)]
mod tests {
    use super::super::fields::{NativeVectorFormat, Spec};
    use crate::mapping::Mapping;

    /// The `ef_search` a one-field stock mapping's field records, if it
    /// writes the plugin's files.
    fn stock(field: &str) -> Option<i32> {
        let text = format!(r#"{{"properties":{{"f":{field}}}}}"#);
        let mapping = Mapping::from_stock(Some(&text), true).expect("mapping");
        let leaves = mapping.leaves();
        let (_, leaf) = leaves.first().expect("a leaf");
        let spec = Spec::in_mapping(leaf, &mapping);
        match spec.vector.expect("a vector").native {
            Some(NativeVectorFormat::StockFaiss { ef_search }) => {
                assert_eq!(super::ef_search(leaf), Some(ef_search));
                Some(ef_search)
            }
            other => {
                assert_eq!(other, None);
                None
            }
        }
    }

    #[test]
    fn the_fields_java_writes_natively_write_the_plugin_s_files() {
        let v = r#""type":"knn_vector","dimension":4"#;
        for (field, want) in [
            (format!("{{{v}}}"), Some(100)),
            (format!(r#"{{{v},"space_type":"cosinesimil"}}"#), Some(100)),
            (format!(r#"{{{v},"space_type":"innerproduct"}}"#), Some(100)),
            (format!(r#"{{{v},"data_type":"float"}}"#), Some(100)),
            (
                format!(
                    r#"{{{v},"method":{{"name":"hnsw","engine":"faiss","parameters":{{"ef_search":50}}}}}}"#
                ),
                Some(50),
            ),
            (format!(r#"{{{v},"method":{{"name":"hnsw"}}}}"#), Some(100)),
            (
                format!(
                    r#"{{{v},"method":{{"name":"hnsw","engine":"faiss","parameters":{{"encoder":{{"name":"flat"}}}}}}}}"#
                ),
                Some(100),
            ),
            (
                format!(r#"{{{v},"method":{{"name":"hnsw","engine":"lucene"}}}}"#),
                None,
            ),
            (format!(r#"{{{v},"data_type":"byte"}}"#), None),
            (format!(r#"{{{v},"mode":"in_memory"}}"#), None),
            (format!(r#"{{{v},"compression_level":"1x"}}"#), None),
        ] {
            assert_eq!(stock(&field), want, "{field}");
        }
    }

    #[test]
    fn a_serverless_mapping_keeps_the_lucene_graph() {
        let mapping = Mapping::from_descriptor(Some(
            r#"{"properties":{"f":{"type":"knn_vector","dimension":4}}}"#,
        ))
        .expect("mapping");
        assert!(!mapping.writes_stock_vectors());
        let leaves = mapping.leaves();
        let (_, leaf) = leaves.first().expect("a leaf");
        assert_eq!(
            Spec::in_mapping(leaf, &mapping)
                .vector
                .and_then(|v| v.native),
            None
        );
    }

    #[test]
    fn only_a_flat_encoder_without_parameters_changes_nothing() {
        use crate::mapping::json::Json;
        let encoder = |name: &str, parameters: Option<Json>| {
            let mut members = vec![("name".to_owned(), Json::Str(name.to_owned()))];
            if let Some(p) = parameters {
                members.push(("parameters".to_owned(), p));
            }
            Json::Obj(members)
        };
        assert!(super::flat_encoder(&encoder("flat", None)));
        assert!(super::flat_encoder(&encoder("flat", Some(Json::Null))));
        assert!(super::flat_encoder(&encoder(
            "flat",
            Some(Json::Obj(Vec::new()))
        )));
        let bits = Json::Obj(vec![("bits".to_owned(), Json::Str("16".to_owned()))]);
        assert!(!super::flat_encoder(&encoder("flat", Some(bits))));
        assert!(!super::flat_encoder(&encoder(
            "flat",
            Some(Json::Str("x".to_owned()))
        )));
        assert!(!super::flat_encoder(&encoder("sq", None)));
    }
}
