//! Vector method provenance used to qualify query controls without changing defaults.

use super::KnnField;
use crate::dsl::tokens::{Kind, Parser};

pub(super) struct Metadata<'a> {
    pub dimension: Option<u32>,
    pub space: Option<&'a str>,
    engine: Option<&'a str>,
    byte: bool,
    ef: Option<usize>,
    plain_type: bool,
    plain_method: bool,
    pub plain_mode: bool,
}

impl Default for Metadata<'_> {
    fn default() -> Self {
        Self {
            dimension: None,
            space: None,
            engine: None,
            byte: false,
            ef: None,
            plain_type: true,
            plain_method: false,
            plain_mode: true,
        }
    }
}

impl<'a> Metadata<'a> {
    pub fn data_type(&mut self, name: &str) {
        self.byte = name.eq_ignore_ascii_case("byte");
        self.plain_type = name.eq_ignore_ascii_case("float");
    }

    pub fn method(&mut self, p: &mut Parser<'a>) {
        self.ef = None;
        let (mut space, mut engine, mut name, mut encoded) = (None, None, None, false);
        while let Some(Kind::FieldName) = p.next_token() {
            let key = p.text();
            p.next_token();
            match key {
                "space_type" => space = Some(p.text()),
                "engine" => engine = Some(p.text()),
                "name" => name = Some(p.text()),
                "parameters" if p.current_token() == Some(Kind::StartObject) => {
                    while let Some(Kind::FieldName) = p.next_token() {
                        let parameter = p.text();
                        p.next_token();
                        if parameter == "ef_search" {
                            self.ef = p.text().parse().ok();
                        }
                        encoded |= parameter == "encoder";
                        p.skip_children();
                    }
                }
                _ => {}
            }
            p.skip_children();
        }
        self.space = space.or(self.space);
        self.engine = engine;
        self.plain_method = name == Some("hnsw") && !encoded;
    }

    pub fn finish(self, dimension: u32, model: Option<&str>) -> KnnField {
        let engine = model.map_or(self.engine, |_| Some("faiss"));
        let mut field = KnnField::named(dimension, self.space, engine).with_byte(self.byte);
        field.ef_search = self.ef;
        field.controls_qualified &= self.plain_method && self.plain_type && self.plain_mode;
        field
    }
}

#[cfg(test)]
mod tests {
    use crate::mapping::{Engine, Mapping};
    use serde_json::json;

    #[test]
    fn nonobject_method_metadata_does_not_consume_sibling_fields() {
        for (method, engine) in [
            ("null", Engine::Lucene),
            ("12", Engine::Lucene),
            (r#""unknown""#, Engine::Lucene),
            ("[]", Engine::Lucene),
            (
                r#"{"name":"hnsw","parameters":null,"engine":"faiss","space_type":"innerproduct"}"#,
                Engine::Faiss,
            ),
        ] {
            let body = format!(
                r#"{{"properties":{{"v":{{"type":"knn_vector","dimension":3,"method":{method}}},"neighbor":{{"type":"keyword","doc_values":false}}}}}}"#
            );
            let mapping = Mapping::from_json(&body).unwrap();
            let vector = mapping.get("v").unwrap().knn.unwrap();
            assert_eq!(vector.dimension, 3, "{body}");
            assert_eq!(vector.engine, engine, "{body}");
            assert!(!vector.controls_qualified, "{body}");
            assert!(!mapping.get("neighbor").unwrap().doc_values, "{body}");
        }
    }

    #[test]
    fn a_replacement_method_does_not_inherit_previous_search_effort() {
        let mapping = Mapping::from_json(
            r#"{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","engine":"lucene","parameters":{"ef_search":123}},"method":{"name":"hnsw","engine":"lucene"}}}}"#,
        ).unwrap();
        let field = mapping.get("v").unwrap().knn.unwrap();
        assert!(field.controls_qualified);
        assert_eq!(field.ef_search, None);
    }

    #[test]
    fn stored_search_effort_is_distinct_from_graph_construction_parameters() {
        for (parameters, expected) in [
            (r#"{"ef_search":123}"#, Some(123)),
            (r#"{"m":16,"ef_construction":64}"#, None),
            (
                r#"{"ef_search":123,"m":16,"ef_construction":64}"#,
                Some(123),
            ),
            (
                r#"{"ef_construction":64,"m":16,"ef_search":123}"#,
                Some(123),
            ),
        ] {
            let body = format!(
                r#"{{"properties":{{"v":{{"type":"knn_vector","dimension":3,"method":{{"name":"hnsw","engine":"lucene","parameters":{parameters}}}}}}}}}"#
            );
            let mapping = Mapping::from_json(&body).unwrap();
            let field = mapping.get("v").unwrap().knn.unwrap();
            assert!(field.controls_qualified, "{body}");
            assert_eq!(field.ef_search, expected, "{body}");
        }
    }

    #[test]
    fn controls_require_declared_plain_lucene_hnsw_without_rewriting_legacy_defaults() {
        for (extra, qualified) in [
            (json!({}), false),
            (json!({"method":{"name":"hnsw"}}), false),
            (json!({"method":{"name":"hnsw","engine":"faiss"}}), false),
            (json!({"method":{"name":"hnsw","engine":"lucene"}}), true),
            (
                json!({"model_id":"trained","method":{"name":"hnsw","engine":"lucene"}}),
                false,
            ),
            (
                json!({"data_type":"half_float","method":{"name":"hnsw","engine":"lucene"}}),
                false,
            ),
            (
                json!({"data_type":"byte","method":{"name":"hnsw","engine":"lucene"}}),
                false,
            ),
            (
                json!({"method":{"name":"hnsw","engine":"lucene","parameters":{"encoder":{"name":"sq"}}}}),
                false,
            ),
            (json!({"method":{"name":"ivf","engine":"lucene"}}), false),
            (
                json!({"mode":"on_disk","method":{"name":"hnsw","engine":"lucene"}}),
                false,
            ),
        ] {
            let mut field = json!({"type":"knn_vector","dimension":3});
            field
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let body = json!({"properties":{"v":field}}).to_string();
            let mapping = Mapping::from_json(&body).unwrap();
            assert_eq!(
                mapping.get("v").unwrap().knn.unwrap().controls_qualified,
                qualified,
                "{body}"
            );
        }
        let mapping =
            Mapping::from_json(r#"{"properties":{"v":{"type":"knn_vector","dimension":3}}}"#)
                .unwrap();
        assert_eq!(
            mapping.get("v").unwrap().knn.unwrap().engine,
            Engine::Lucene
        );
    }
}
