//! The `geo_point` and `geo_shape` fields of a mapping.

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

/// `LegacyGeoShapeFieldMapper.DeprecatedParameters`: any of them makes the
/// field a prefix-tree `geo_shape`, which this node does not index.
const LEGACY_SHAPE_PARAMS: [&str; 6] = [
    "strategy",
    "tree",
    "tree_levels",
    "precision",
    "distance_error_pct",
    "points_only",
];

/// `ShapeBuilder.Orientation.fromString(node.toString())`, as an explicit
/// flag that is true for `RIGHT`.
fn orientation(node: &Json) -> Result<Value, MappingError> {
    if *node == Json::Null {
        return Err(MappingError::null_pointer(
            "Cannot invoke \"Object.toString()\" because \"fieldNode\" is null",
        ));
    }
    let text = node.java_string().to_lowercase();
    match text.as_str() {
        "right" | "counterclockwise" | "ccw" => Ok(Value::Explicit(true, true)),
        "left" | "clockwise" | "cw" => Ok(Value::Explicit(false, true)),
        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
        _ => Err(MappingError::illegal_argument(&format!(
            "Unknown orientation [{text}]"
        ))),
    }
}

/// The order a geometry mapper's parsers take a field's parameters in:
/// `AbstractShapeGeometryFieldMapper.TypeParser`'s (the legacy parameters,
/// `orientation`, `coerce`), then `AbstractGeometryFieldMapper.TypeParser`'s
/// flags, then `TypeParsers.parseField`'s and what is left. Each pass keeps
/// the mapping's order, so a stable sort by pass replays them.
pub(super) fn pass(ty: FieldType, key: &str) -> u8 {
    if ty != FieldType::GeoShape {
        return 0;
    }
    if LEGACY_SHAPE_PARAMS.contains(&key) || key == "orientation" || key == "coerce" {
        0
    } else if GEO_FLAGS.contains(&key) {
        1
    } else {
        2
    }
}

/// Reads parameter `key` of a field of type `ty`: a geometry mapper's flags
/// and `orientation` as its parser reads them, any other parameter as
/// [`super::read::parse_value`] does.
pub(super) fn parameter(
    name: &str,
    ty: FieldType,
    def: &super::params::Def,
    key: &str,
    node: &Json,
) -> Result<Value, MappingError> {
    let geometry = matches!(ty, FieldType::GeoPoint | FieldType::GeoShape);
    if geometry && GEO_FLAGS.contains(&key) || ty == FieldType::GeoShape && key == "coerce" {
        geo_flag(name, key, node)
    } else if ty == FieldType::GeoShape && key == "orientation" {
        orientation(node)
    } else {
        super::read::parse_value(name, ty, def, node)
    }
}

/// `TypeParsers.checkNull`: a `geo_shape` parameter the geometry passes left
/// to `parseField` must not be null.
pub(super) fn check_null(ty: FieldType, key: &str, node: &Json) -> Result<(), MappingError> {
    if *node == Json::Null && pass(ty, key) == 2 {
        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
        return Err(MappingError::mapper_parsing(&format!(
            "[{key}] must not have a [null] value"
        )));
    }
    Ok(())
}

/// A legacy prefix-tree parameter on a `geo_shape`, refused: the Java builds
/// a `LegacyGeoShapeFieldMapper` for it, which this node does not port.
pub(super) fn legacy_shape(ty: FieldType, name: &str, key: &str) -> Result<(), MappingError> {
    if ty == FieldType::GeoShape && LEGACY_SHAPE_PARAMS.contains(&key) {
        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
        return Err(MappingError::unsupported(&format!(
            "the legacy prefix-tree parameter [{key}] on the geo_shape field [{name}]"
        )));
    }
    Ok(())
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

impl super::Leaf {
    /// A `geo_shape`'s parameters after its `type`, then the closing brace:
    /// `FieldMapper.doXContentBody` writes the multi-fields and `copy_to`
    /// after `store`, before `meta` and the geometry mapper's own.
    pub(super) fn write_shape_body(&self, out: &mut String) {
        let defs = self.ty().defs();
        let split = defs.iter().position(|d| d.name == "meta").unwrap_or(0);
        for i in 0..split {
            self.write_param(i, out);
        }
        self.write_multi_fields(out);
        super::copy_to::write(self.copy_to(), out);
        for i in split..defs.len() {
            self.write_param(i, out);
        }
        out.push('}');
    }
}

impl Mapping {
    /// A `geo_point` or `geo_shape` field is accepted only by a caller that
    /// indexes it.
    pub(super) fn check_geo(&self, options: ParseOptions) -> Result<(), MappingError> {
        if options.geo {
            return Ok(());
        }
        for (name, leaf) in self.leaves() {
            if matches!(leaf.ty(), FieldType::GeoPoint | FieldType::GeoShape) {
                // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                return Err(MappingError::unsupported(&format!(
                    "field type [{}] on field [{name}]",
                    leaf.ty().name()
                )));
            }
        }
        Ok(())
    }
}
