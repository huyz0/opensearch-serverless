//! The `geo_point` fields of a mapping.

use super::json::Json;
use super::params::Value;
use super::{FieldType, Mapping, MappingError, ParseOptions};

/// The flags `AbstractPointGeometryFieldMapper`'s parser reads with
/// `XContentMapValues.nodeBooleanValue(node, name + "." + key)`.
const GEO_FLAGS: [&str; 2] = ["ignore_malformed", "ignore_z_value"];

/// A geo_point flag as that parser reads it: `null` is a `NullPointerException`
/// in `node.toString()`, and a bad value is `Could not convert [<name>.<key>] to boolean`.
fn geo_flag(name: &str, key: &str, node: &Json) -> Result<Value, MappingError> {
    if *node == Json::Null {
        return Err(MappingError::null_pointer(
            "Cannot invoke \"Object.toString()\" because \"node\" is null",
        ));
    }
    // ALLOC: mapping parse, merge or error path; one short name.
    super::params::named_bool(&format!("{name}.{key}"), node).map(Value::Bool)
}

/// Reads parameter `key` of a field of type `ty`: a geo_point's flags as its
/// parser reads them, any other parameter as [`super::read::parse_value`] does.
pub(super) fn parameter(
    name: &str,
    ty: FieldType,
    def: &super::params::Def,
    key: &str,
    node: &Json,
) -> Result<Value, MappingError> {
    if ty == FieldType::GeoPoint && GEO_FLAGS.contains(&key) {
        geo_flag(name, key, node)
    } else {
        super::read::parse_value(name, ty, def, node)
    }
}

/// The error the geometry mapper's parser gives after the loop: every
/// parameter it did not read, together, in order.
pub(super) fn unsupported_parameters(name: &str, left: &[(String, Json)]) -> MappingError {
    // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
    MappingError::mapper_parsing(&format!(
        "Mapping definition for [{name}] has unsupported parameters: {}",
        super::object::remaining(left)
    ))
}

impl Mapping {
    /// A `geo_point` field is accepted only by a caller that indexes it.
    pub(super) fn check_geo(&self, options: ParseOptions) -> Result<(), MappingError> {
        if options.geo {
            return Ok(());
        }
        for (name, leaf) in self.leaves() {
            if leaf.ty() == FieldType::GeoPoint {
                // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                return Err(MappingError::unsupported(&format!(
                    "field type [geo_point] on field [{name}]"
                )));
            }
        }
        Ok(())
    }
}
