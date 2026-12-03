//! The `geo_shape` query: `GeoShapeQueryBuilder.fromXContent` and
//! `AbstractGeometryQueryBuilder.parsedParamsFromXContent`
//! (server/src/main/java/org/opensearch/index/query/) at OpenSearch 3.10.0.
//! The inline `shape` is read by the legacy `ShapeParser`
//! ([`oss_doc::geometry::parse_legacy_shape`]) and built once the whole
//! query is read, as the Java's constructor builds it.

use oss_doc::geometry::{Geometry, LegacyShape, parse_legacy_shape};
use oss_doc::mapping::MappingError;
use oss_doc::mapping::json::Json;

use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{bool_value, float_value};
use crate::failure::Failure;

/// `ShapeRelation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relation {
    /// `intersects`, the default.
    Intersects,
    /// `disjoint`.
    Disjoint,
    /// `within`.
    Within,
    /// `contains`.
    Contains,
}

impl Relation {
    /// `getRelationByName`: any case.
    fn named(name: &str) -> Option<Self> {
        match name.to_lowercase().as_str() {
            "intersects" => Some(Relation::Intersects),
            "disjoint" => Some(Relation::Disjoint),
            "within" => Some(Relation::Within),
            "contains" => Some(Relation::Contains),
            _ => None,
        }
    }

    /// `getRelationName()`.
    pub fn name(self) -> &'static str {
        match self {
            Relation::Intersects => "intersects",
            Relation::Disjoint => "disjoint",
            Relation::Within => "within",
            Relation::Contains => "contains",
        }
    }

    /// The enum constant's name, as `toString()` prints it.
    pub fn constant(self) -> &'static str {
        match self {
            Relation::Intersects => "INTERSECTS",
            Relation::Disjoint => "DISJOINT",
            Relation::Within => "WITHIN",
            Relation::Contains => "CONTAINS",
        }
    }
}

/// A parsed `geo_shape` query.
#[derive(Clone, Debug, PartialEq)]
pub struct GeoShape {
    /// The field.
    pub field: String,
    /// The shape, built.
    pub shape: Geometry,
    /// `relation`.
    pub relation: Relation,
    /// `ignore_unmapped`.
    pub ignore_unmapped: bool,
    /// The boost: 0 when the query names none, as the Java's parsed
    /// parameters leave it.
    pub boost: f32,
}

/// How deep a captured shape may nest; the legacy parser refuses deeper
/// than 100 levels with the same message.
const MAX_SHAPE_DEPTH: usize = 128;

/// The value the parser is on, read whole as the legacy parser takes it;
/// the parser ends on its last token.
fn capture(p: &mut Parser<'_>, depth: usize) -> Result<Json, DslError> {
    if depth > MAX_SHAPE_DEPTH {
        return Err(DslError::Failure(shape_failure(
            &MappingError::unsupported("a geo_shape nested more than 100 levels deep"),
        )));
    }
    let deeper = depth.saturating_add(1);
    Ok(match p.current_token() {
        Some(Kind::StartObject) => {
            // ALLOC: one member a member of the shape, bounded by the body's recording.
            let mut members = Vec::new();
            while p.next_token() == Some(Kind::FieldName) {
                // ALLOC: one key a member of the shape, bounded by the body's recording.
                let key = p.text().to_owned();
                p.next_token();
                members.push((key, capture(p, deeper)?));
            }
            Json::Obj(members)
        }
        Some(Kind::StartArray) => {
            // ALLOC: one element an element of the shape, bounded by the body's recording.
            let mut items = Vec::new();
            while !matches!(p.next_token(), Some(Kind::EndArray) | None) {
                items.push(capture(p, deeper)?);
            }
            Json::Arr(items)
        }
        // ALLOC: one string a value of the shape, bounded by the body's recording.
        Some(Kind::String) => Json::Str(p.text().to_owned()),
        // ALLOC: one number a value of the shape, bounded by the body's recording.
        Some(Kind::Number) => Json::Num(p.text().to_owned()),
        Some(Kind::Bool) => Json::Bool(p.text() == "true"),
        _ => Json::Null,
    })
}

/// A refusal of the shape, as the exception chain the Java throws.
pub(crate) fn shape_failure(e: &MappingError) -> Failure {
    let failure = match e.ty {
        // `OpenSearchParseException` and `OpenSearchException`.
        "parse_exception" | "exception" => Failure::opensearch(e.ty, e.reason.clone()),
        oss_doc::mapping::UNSUPPORTED => {
            // ALLOC: error path; one message.
            crate::lucene_query::unsupported(&e.reason)
        }
        // ALLOC: error path; one message.
        ty => Failure::plain(ty, e.reason.clone()),
    };
    match &e.caused_by {
        Some(cause) => failure.caused_by(shape_failure(cause)),
        None => failure,
    }
}

/// `Token.isValue()` as XContent has it: `null` is no value.
fn is_value(kind: Kind) -> bool {
    kind.is_value() && kind != Kind::Null
}

/// `parser.text()`: a value's text; `null` and structure have none.
fn text<'r>(p: &Parser<'r>) -> Result<&'r str, DslError> {
    match p.current_token() {
        Some(k) if is_value(k) => Ok(p.text()),
        other => {
            let at = p.location();
            Err(DslError::Failure(Failure::plain(
                "illegal_state_exception",
                // ALLOC: error path; one message.
                format!(
                    "Can't get text on a {} at {}:{}",
                    other.map_or("null", Kind::name),
                    at.line,
                    at.column
                ),
            )))
        }
    }
}

fn unsupported_param(p: &Parser<'_>, name: &str) -> DslError {
    // ALLOC: error path; one message.
    DslError::parsing(p.location(), format!("query does not support [{name}]"))
}

/// What the query object holds, as `ParsedGeoShapeQueryParams` holds it.
#[derive(Default)]
struct Params {
    field: Option<String>,
    relation: Option<Relation>,
    term_strategy: bool,
    shape: Option<LegacyShape>,
    id: Option<String>,
    boost: f32,
    ignore_unmapped: bool,
}

/// `indexed_shape`'s object: only `id` is kept; the parser is on its value.
fn indexed_shape(p: &mut Parser<'_>, params: &mut Params) -> Result<(), DslError> {
    // ALLOC: one per request; bounded by the body's recording.
    let mut name = String::new();
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => return Ok(()),
            Some(Kind::FieldName) => {
                // ALLOC: one per request; bounded by the body's recording.
                name = p.text().to_owned();
            }
            Some(k) if is_value(k) => {
                if name == "id" {
                    // ALLOC: one id per request; bounded by the body's recording.
                    params.id = Some(text(p)?.to_owned());
                }
            }
            Some(k) => {
                return Err(DslError::parsing(
                    p.location(),
                    // ALLOC: error path; one message.
                    format!("unknown token [{}] after [{name}]", k.name()),
                ));
            }
        }
    }
}

/// The field's object; the parser is on its start.
fn field_object(p: &mut Parser<'_>, params: &mut Params) -> Result<(), DslError> {
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => return Ok(()),
            Some(Kind::FieldName) => {
                // ALLOC: one per request; bounded by the body's recording.
                let name = p.text().to_owned();
                p.next_token();
                match name.as_str() {
                    "relation" => {
                        let given = text(p)?;
                        params.relation = Some(Relation::named(given).ok_or_else(|| {
                            DslError::parsing(
                                p.location(),
                                // ALLOC: error path; one message.
                                format!("Unknown shape operation [{given} ]"),
                            )
                        })?);
                    }
                    "shape" => {
                        let value = capture(p, 0)?;
                        params.shape = parse_legacy_shape(&value)
                            .map_err(|e| DslError::Failure(shape_failure(&e)))?;
                    }
                    "strategy" => {
                        let given = text(p)?;
                        params.term_strategy = match given {
                            "term" => true,
                            "recursive" => false,
                            _ => {
                                return Err(DslError::parsing(
                                    p.location(),
                                    // ALLOC: error path; one message.
                                    format!("Unknown strategy [{given} ]"),
                                ));
                            }
                        };
                    }
                    "indexed_shape" => indexed_shape(p, params)?,
                    other => return Err(unsupported_param(p, other)),
                }
            }
            Some(_) => {}
        }
    }
}

/// `GeoShapeQueryBuilder.fromXContent`: the parser is on the query
/// object's start.
pub fn parse(p: &mut Parser<'_>) -> Result<GeoShape, DslError> {
    let mut params = Params::default();
    // ALLOC: one per request; bounded by the body's recording.
    let mut current = String::new();
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {
                // ALLOC: one per request; bounded by the body's recording.
                current = p.text().to_owned();
            }
            Some(Kind::StartObject) => {
                if params.field.is_some() {
                    return Err(DslError::parsing(
                        p.location(),
                        // ALLOC: error path; one message.
                        format!("point specified twice. [{current}]"),
                    ));
                }
                params.field = Some(current.clone());
                field_object(p, &mut params)?;
            }
            Some(k) if is_value(k) => match current.as_str() {
                "boost" => params.boost = float_value(p)?,
                // `parser.text()`: any value names the query.
                // ALLOC: one name a named query, at most 64 a search.
                "_name" => p.set_name(p.text().to_owned()),
                "ignore_unmapped" => params.ignore_unmapped = bool_value(p)?,
                other => return Err(unsupported_param(p, other)),
            },
            Some(_) => {}
        }
    }
    construct(params)
}

/// The builder's constructor, then `relation`, `strategy` and `boost`.
fn construct(params: Params) -> Result<GeoShape, DslError> {
    let shape = params
        .shape
        .as_ref()
        .map(LegacyShape::build)
        .transpose()
        .map_err(|e| DslError::Failure(shape_failure(&e)))?;
    let field = params
        .field
        .ok_or_else(|| DslError::illegal("fieldName is required"))?;
    if shape.is_none() && params.id.is_none() {
        return Err(DslError::illegal(
            "either shape or indexedShapeId is required",
        ));
    }
    let relation = params.relation.unwrap_or(Relation::Intersects);
    if params.term_strategy && relation != Relation::Intersects {
        return Err(DslError::illegal(
            // ALLOC: error path; one message.
            format!(
                "strategy [term] only supports relation [intersects] found relation [{}]",
                relation.name()
            ),
        ));
    }
    // `checkNegativeBoost`: `Float.compare`, so `-0.0` is negative too.
    if params.boost.is_sign_negative() && !params.boost.is_nan() {
        return Err(DslError::illegal(
            "negative [boost] are not allowed in [geo_shape], use a value between 0 and 1 to deboost",
        ));
    }
    let Some(shape) = shape else {
        return Err(DslError::unsupported(
            "the [geo_shape] query's [indexed_shape]",
        ));
    };
    Ok(GeoShape {
        field,
        shape,
        relation,
        ignore_unmapped: params.ignore_unmapped,
        boost: params.boost,
    })
}
