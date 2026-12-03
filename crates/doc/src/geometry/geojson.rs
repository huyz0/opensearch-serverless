//! `GeoJson.fromXContent`: a GeoJSON object read by its
//! `ConstructingObjectParser` ("geojson", unknown fields ignored), then built
//! by `createGeometry`.
//!
//! The object's members are read in order as `ObjectParser` reads them; the
//! `coordinates` array is read token by token as `parseCoordinates` reads
//! it, so a malformed array fails as Java's does. Java prefixes each
//! `XContentParseException` with the token's location; these messages leave
//! it out.

use super::coordinates::{MUST_BE_NUMBERS, Node, Read, coordinates};
use super::{Circle, Geometry, Options, parse_distance};
use crate::mapping::MappingError;
use crate::mapping::json::Json;

/// The parser's name in its messages.
const NAME: &str = "geojson";

/// The five constructor arguments, in their declared order.
const ARGS: usize = 5;

/// `XContentParser.Token`'s name for the token a value starts with.
fn token(value: &Json) -> &'static str {
    match value {
        Json::Null => "VALUE_NULL",
        Json::Bool(_) => "VALUE_BOOLEAN",
        Json::Num(_) => "VALUE_NUMBER",
        Json::Str(_) => "VALUE_STRING",
        Json::Arr(_) => "START_ARRAY",
        Json::Obj(_) => "START_OBJECT",
    }
}

/// `FieldParser.assertSupports`' refusal.
fn unsupported(key: &str, value: &Json) -> MappingError {
    // ALLOC: error path; one message.
    MappingError::x_content_parse(&format!(
        "[{NAME}] {key} doesn't support values of type: {}",
        token(value)
    ))
}

/// `ObjectParser.parseValue`'s wrapping of a field parser's failure.
fn failed_field(key: &str, cause: MappingError) -> MappingError {
    // ALLOC: error path; one message.
    MappingError::x_content_parse(&format!("[{NAME}] failed to parse field [{key}]"))
        .caused_by(cause)
}

/// `ConstructingObjectParser.buildTarget`'s wrapping of the builder's failure.
fn failed_build(cause: MappingError) -> MappingError {
    let lower = cause.ty == "x_content_parse_exception";
    let first = if lower { "failed" } else { "Failed" };
    // ALLOC: error path; one message.
    MappingError::x_content_parse(&format!(
        "{first} to build [{NAME}] after last required field arrived"
    ))
    .caused_by(cause)
}

/// The constructor arguments as they arrive.
#[derive(Default)]
struct Args {
    ty: Option<String>,
    coordinates: Option<Node>,
    geometries: Option<Vec<Geometry>>,
    orientation: Option<String>,
    radius: Option<f64>,
    collected: usize,
}

/// `PARSER.apply`: the object's members, then the geometry they build.
pub(super) fn parse(
    members: &[(String, Json)],
    options: Options,
) -> Result<Geometry, MappingError> {
    let mut args = Args::default();
    for (key, value) in members {
        match key.as_str() {
            "type" => match value {
                // ALLOC: one name a geometry.
                Json::Str(s) => args.ty = Some(s.clone()),
                other => return Err(unsupported(key, other)),
            },
            "coordinates" => match value {
                Json::Arr(_) => match coordinates(value) {
                    Read::Node(node) => args.coordinates = Some(node),
                    Read::Failed(e) => return Err(failed_field(key, e)),
                    Read::NotEnded(e) => return Err(e),
                },
                Json::Obj(_) => return Err(unsupported(key, value)),
                // `VALUE_ARRAY` lets a scalar in, and `parseCoordinates` then
                // reads the token after it: a field name or the object's end.
                _ => {
                    return Err(failed_field(
                        key,
                        MappingError::opensearch_parse(MUST_BE_NUMBERS),
                    ));
                }
            },
            "geometries" => match value {
                Json::Arr(items) => {
                    args.geometries =
                        Some(geometries(items, options).map_err(|e| failed_field(key, e))?);
                }
                // ALLOC: one geometry.
                Json::Obj(members) => {
                    args.geometries = Some(vec![
                        parse(members, options).map_err(|e| failed_field(key, e))?,
                    ]);
                }
                other => return Err(unsupported(key, other)),
            },
            "orientation" => match value {
                // ALLOC: one orientation a geometry.
                Json::Str(s) => args.orientation = Some(s.clone()),
                other => return Err(unsupported(key, other)),
            },
            "radius" => match value {
                Json::Str(s) => {
                    args.radius = Some(parse_distance(s).map_err(|e| failed_field(key, e))?)
                }
                other => return Err(unsupported(key, other)),
            },
            _ => continue,
        }
        args.collected = args.collected.saturating_add(1);
        // With every constructor argument in, the target is built at once, and
        // its failure is the field's. It always fails: no shape type takes
        // both `coordinates` and `geometries`, so the members after it are
        // never read.
        if args.collected == ARGS {
            return build(&mut args, options).map_err(|e| failed_field(key, failed_build(e)));
        }
    }
    if args.ty.is_none() {
        return Err(MappingError::illegal_argument("Required [type]"));
    }
    build(&mut args, options).map_err(failed_build)
}

/// `geometries` as an array: each member an object, a geometry.
fn geometries(items: &[Json], options: Options) -> Result<Vec<Geometry>, MappingError> {
    // ALLOC: one geometry a member, bounded by the document's bytes.
    let mut out = Vec::with_capacity(items.len());
    let mut rest = items.iter();
    while let Some(item) = rest.next() {
        let members = match item {
            Json::Arr(_) => {
                return Err(MappingError::illegal_state(
                    "expected value but got [START_ARRAY]",
                ));
            }
            Json::Obj(members) => members,
            // `ObjectParser.parse` off an object reads the next token, so a
            // value before an object is passed over and the object read.
            _ => match rest.next() {
                Some(Json::Obj(members)) => members,
                next => {
                    let found = next.map_or("END_ARRAY", token);
                    // ALLOC: error path; one message.
                    return Err(MappingError::x_content_parse(&format!(
                        "[{NAME}] Expected START_OBJECT but was: {found}"
                    )));
                }
            },
        };
        out.push(parse(members, options)?);
    }
    Ok(out)
}

/// `orientationFromString`.
fn orientation(text: &str) -> Result<bool, MappingError> {
    match text.to_lowercase().as_str() {
        "right" | "counterclockwise" | "ccw" => Ok(true),
        "left" | "clockwise" | "cw" => Ok(false),
        // ALLOC: error path; one message.
        other => Err(MappingError::illegal_argument(&format!(
            "Unknown orientation [{other}]"
        ))),
    }
}

/// `verifyNulls`.
fn verify_nulls(
    ty: &str,
    geometries: bool,
    orientation: bool,
    radius: bool,
) -> Result<(), MappingError> {
    let refuse = |what: &str| {
        // ALLOC: error path; one message.
        Err(MappingError::opensearch_parse(&format!(
            "parameter {what} is not supported for type {ty}"
        )))
    };
    if geometries {
        return refuse("geometries");
    }
    if orientation {
        return refuse("orientation");
    }
    if radius {
        return refuse("radius");
    }
    Ok(())
}

/// The builder: `orientationFromString`, then `createGeometry`.
fn build(args: &mut Args, options: Options) -> Result<Geometry, MappingError> {
    let given = args.orientation.as_deref().map(orientation).transpose()?;
    let ty = args.ty.clone().unwrap_or_default();
    let shape = if ty.eq_ignore_ascii_case("bbox") {
        "ENVELOPE".to_owned()
    } else {
        // `ShapeType.forName`: `valueOf` of the upper-cased name.
        let upper = ty.to_uppercase();
        const TYPES: &[&str] = &[
            "POINT",
            "MULTIPOINT",
            "LINESTRING",
            "MULTILINESTRING",
            "POLYGON",
            "MULTIPOLYGON",
            "GEOMETRYCOLLECTION",
            "LINEARRING",
            "ENVELOPE",
            "CIRCLE",
        ];
        if !TYPES.contains(&upper.as_str()) {
            // ALLOC: error path; one message.
            return Err(MappingError::illegal_argument(&format!(
                "No enum constant org.opensearch.geometry.ShapeType.{upper}"
            )));
        }
        upper
    };
    let (has_geometries, has_orientation, has_radius) = (
        args.geometries.is_some(),
        given.is_some(),
        args.radius.is_some(),
    );
    if shape == "GEOMETRYCOLLECTION" {
        let Some(geometries) = args.geometries.take() else {
            return Err(MappingError::opensearch_parse("geometries not included"));
        };
        if args.coordinates.is_some() {
            // ALLOC: error path; one message.
            return Err(MappingError::opensearch_parse(&format!(
                "parameter coordinates is not supported for type {ty}"
            )));
        }
        verify_nulls(&ty, false, has_orientation, has_radius)?;
        return Geometry::collection_of(geometries);
    }
    let Some(coordinates) = args.coordinates.take() else {
        return Err(MappingError::opensearch_parse("coordinates not included"));
    };
    let polygon_orientation = given.unwrap_or(options.right_orientation);
    match shape.as_str() {
        "CIRCLE" => {
            let Some(radius) = args.radius else {
                return Err(MappingError::opensearch_parse("radius is not specified"));
            };
            verify_nulls(&ty, has_geometries, has_orientation, false)?;
            let p = coordinates.as_point()?;
            Ok(Geometry::Circle(Circle::new(p.x, p.y, p.z, radius)?))
        }
        "POINT" => {
            verify_nulls(&ty, has_geometries, has_orientation, has_radius)?;
            Ok(Geometry::Point(coordinates.as_point()?))
        }
        "MULTIPOINT" => {
            verify_nulls(&ty, has_geometries, has_orientation, has_radius)?;
            coordinates.as_multi_point()
        }
        "LINESTRING" => {
            verify_nulls(&ty, has_geometries, has_orientation, has_radius)?;
            Ok(Geometry::Line(coordinates.as_line(options.coerce)?))
        }
        "MULTILINESTRING" => {
            verify_nulls(&ty, has_geometries, has_orientation, has_radius)?;
            let lines = coordinates
                .children()?
                .iter()
                .map(|n| n.as_line(options.coerce))
                .collect::<Result<Vec<_>, _>>()?;
            Geometry::multi_line(lines)
        }
        "POLYGON" => {
            verify_nulls(&ty, has_geometries, false, has_radius)?;
            Ok(Geometry::Polygon(
                coordinates.as_polygon(polygon_orientation, options.coerce)?,
            ))
        }
        "MULTIPOLYGON" => {
            verify_nulls(&ty, has_geometries, false, has_radius)?;
            let polygons = coordinates
                .children()?
                .iter()
                .map(|n| n.as_polygon(polygon_orientation, options.coerce))
                .collect::<Result<Vec<_>, _>>()?;
            Geometry::multi_polygon(polygons)
        }
        "ENVELOPE" => {
            verify_nulls(&ty, has_geometries, has_orientation, has_radius)?;
            coordinates.as_rectangle()
        }
        // ALLOC: error path; one message.
        _ => Err(MappingError::opensearch_parse(&format!(
            "unsupported shape type {ty}"
        ))),
    }
}
