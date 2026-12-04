//! Refuse new encoders that the existing Lucene HNSW format cannot honor.

use super::{FieldType, Leaf, Mapping, MappingError, Value, json::Json};

fn binary(params: Option<&Json>) -> bool {
    params
        .and_then(|p| p.get("encoder"))
        .and_then(|e| e.get("name"))
        .is_some_and(|n| matches!(n, Json::Str(s) if s == "binary"))
}

pub(super) fn check_template(name: &str, members: &[(String, Json)]) -> Result<(), MappingError> {
    let member = |key: &str| members.iter().find(|(k, _)| k == key).map(|(_, v)| v);
    if binary(member("method").and_then(|m| m.get("parameters"))) {
        return Err(refusal(name));
    }
    for key in ["fields", "properties"] {
        if let Some(Json::Obj(fields)) = member(key) {
            for (_, field) in fields {
                if let Json::Obj(members) = field {
                    check_template(name, members)?;
                }
            }
        }
    }
    Ok(())
}

impl Mapping {
    /// Stored descriptors retain the historical unquantized format. New
    /// requests cannot promise binary quantization that the writer lacks.
    pub(super) fn check_new_knn_encoders(&self) -> Result<(), MappingError> {
        for (name, leaf) in self.leaves() {
            check_leaf(&name, leaf)?;
        }
        for template in self.templates() {
            template.check_knn_encoder()?;
        }
        Ok(())
    }
}

pub(super) fn check_leaf(name: &str, leaf: &Leaf) -> Result<(), MappingError> {
    if leaf.ty() == FieldType::Knn
        && let Some(Value::Method(method)) = leaf.get("method")
        && method.params.as_ref().is_some_and(|params| {
            params.iter().any(|(key, encoder)| {
                key == "encoder"
                    && encoder
                        .get("name")
                        .is_some_and(|n| matches!(n, Json::Str(s) if s == "binary"))
            })
        })
    {
        return Err(refusal(name));
    }
    for (_, child) in leaf.multi_fields() {
        check_leaf(name, child)?;
    }
    Ok(())
}

pub(super) fn refusal(name: &str) -> MappingError {
    // ALLOC: mapping error path; one field name bounded by the mapping body.
    MappingError::unsupported(&format!(
        "knn_vector [{name}] with encoder [binary]: binary quantization is not supported by this node"
    ))
}
