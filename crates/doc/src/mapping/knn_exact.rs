//! Canonical binary doc values for vectors on an index with ANN disabled,
//! and the reading of a stock index's stored mapping that applies them.

use super::{FieldType, Leaf, Limits, Mapper, Mapping, MappingError, Object, ParseOptions, Value};

impl Mapping {
    /// As [`Mapping::from_descriptor`], for the mapping a stock index's
    /// metadata holds: Java stores a vector field as it was given, so on an
    /// index without `index.knn: true` it is read as the exact-only field
    /// the k-NN plugin writes there, with binary doc values.
    ///
    /// # Errors
    ///
    /// As [`Mapping::parse`].
    pub fn from_stock(text: Option<&str>, index_knn: bool) -> Result<Self, MappingError> {
        match text {
            None => Ok(Mapping::default()),
            Some(t) => Self::parse_inner(
                t.as_bytes(),
                ParseOptions {
                    knn: Some(index_knn),
                    ..ParseOptions::STORED
                },
                false,
                true,
                None,
                Limits::default(),
            ),
        }
    }
}

pub(crate) fn apply(next: &mut Object, prior: Option<&Object>) -> Result<(), MappingError> {
    object(next, prior, prior.is_some())
}

fn object(next: &mut Object, prior: Option<&Object>, updating: bool) -> Result<(), MappingError> {
    for (name, mapper) in next.children_mut() {
        let old = prior.and_then(|node| node.child(name));
        match mapper {
            Mapper::Object(node) => object(
                node,
                match old {
                    Some(Mapper::Object(old)) => Some(old),
                    _ => None,
                },
                updating,
            )?,
            Mapper::Leaf(field) => leaf(
                name,
                field,
                match old {
                    Some(Mapper::Leaf(old)) => Some(old),
                    _ => None,
                },
                updating,
            )?,
        }
    }
    Ok(())
}

fn leaf(
    name: &str,
    next: &mut Leaf,
    prior: Option<&Leaf>,
    updating: bool,
) -> Result<(), MappingError> {
    if next.ty() == FieldType::Knn {
        normalize(
            name,
            next,
            prior.filter(|p| p.ty() == FieldType::Knn),
            updating,
        )?;
    }
    for (name, field) in &mut next.fields {
        let old = prior.and_then(|p| {
            p.multi_fields()
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, f)| f)
        });
        leaf(name, field, old, updating)?;
    }
    Ok(())
}

fn normalize(
    name: &str,
    next: &mut Leaf,
    prior: Option<&Leaf>,
    updating: bool,
) -> Result<(), MappingError> {
    if let Some(old) = prior.filter(|p| !p.uses_exact_knn_values(false)) {
        // Older mapping updates could install graph fields on an index with
        // ANN disabled. Preserve their storage contract on a mapping echo.
        if ["method", "model_id", "doc_values"]
            .into_iter()
            .all(|key| next.get(key) == old.get(key))
        {
            return Ok(());
        }
        return Err(MappingError::illegal_argument(
            "Cannot change vector storage on an existing field; create a new field or reindex",
        ));
    }
    if matches!(next.get("method"), Some(Value::Method(_)))
        || next.get("model_id").and_then(Value::text).is_some()
    {
        let error = MappingError::illegal_argument(
            "Cannot set modelId or method parameters when index.knn setting is false",
        );
        return Err(if updating {
            error
        } else {
            error.failed_to_parse()
        });
    }
    if next.get("data_type").and_then(Value::text) == Some("BYTE") {
        // ALLOC: error path; one field name bounded by the mapping.
        return Err(MappingError::unsupported(&format!(
            "exact-only knn_vector [{name}] with data_type [byte]"
        )));
    }
    next.set("doc_values", Value::Bool(true));
    Ok(())
}
