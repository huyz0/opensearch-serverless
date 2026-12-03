//! A `geo_shape` field's value: `AbstractGeometryFieldMapper.parse` with
//! `GeoShapeParser` and `GeoShapeIndexer`. The value is parsed, cut at the
//! antimeridian, and turned into `LatLonShape` triangles and the shape doc
//! value here, inside the Java's `try`, so a failure anywhere is wrapped as
//! `failed to parse field` or ignored under `ignore_malformed`.

use lucene_index::document::{IndexableField, LatLonShape, ShapeTriangle, TRIANGLE_BYTES};
use lucene_util::geo::{Line as LuceneLine, Polygon as LucenePolygon};

use crate::geometry::{self, Geometry, Line, Options, Polygon, Rectangle};
use crate::mapping::json::Json;
use crate::mapping::{Leaf, MappingError, Value};

use super::reader::Tok;
use super::values::FieldValue;
use super::walk::Parser;

/// `GeoUtils.MAX_LON` and `MIN_LON`.
const MAX_LON: f64 = 180.0;
const MIN_LON: f64 = -180.0;

fn flag(leaf: &Leaf, name: &str) -> bool {
    leaf.get(name).is_some_and(Value::flag)
}

/// A Lucene refusal, as the `IllegalArgumentException` it is in Java.
fn lucene(e: impl std::fmt::Display) -> MappingError {
    // ALLOC: error path; one message.
    MappingError::illegal_argument(&e.to_string())
}

/// `GeoShapeUtils.toLucenePolygon(Polygon)`.
fn lucene_polygon(polygon: &Polygon) -> Result<LucenePolygon, MappingError> {
    let holes = polygon
        .holes
        .iter()
        .map(|h| LucenePolygon::new(&h.y, &h.x, Vec::new()).map_err(lucene))
        .collect::<Result<Vec<_>, _>>()?;
    LucenePolygon::new(&polygon.shell.y, &polygon.shell.x, holes).map_err(lucene)
}

/// `GeoShapeUtils.toLucenePolygon(Rectangle)` of the box `min_lon..max_lon`.
fn lucene_box(r: &Rectangle, min_lon: f64, max_lon: f64) -> Result<LucenePolygon, MappingError> {
    LucenePolygon::new(
        &[r.min_y, r.min_y, r.max_y, r.max_y, r.min_y],
        &[min_lon, max_lon, max_lon, min_lon, min_lon],
        Vec::new(),
    )
    .map_err(lucene)
}

/// `GeoShapeIndexer.LuceneGeometryIndexer`: the triangles of `shape`, a
/// geometry `prepare` returned.
fn index_shape(
    name: &str,
    shape: &Geometry,
    out: &mut Vec<ShapeTriangle>,
) -> Result<(), MappingError> {
    let fields = match shape {
        Geometry::Circle(_) => {
            return Err(MappingError::illegal_argument(
                "invalid shape type found [Circle] while indexing shape",
            ));
        }
        Geometry::Collection(members) => {
            for m in members {
                index_shape(name, m, out)?;
            }
            return Ok(());
        }
        Geometry::Line(line) => line_fields(name, line)?,
        Geometry::MultiLine(lines) => {
            for line in lines {
                // ALLOC: one triangle a segment, bounded by the document's points.
                out.extend(line_fields(name, line)?);
            }
            return Ok(());
        }
        Geometry::MultiPoint(points) => {
            for p in points {
                // ALLOC: one triangle a point of the document.
                out.extend(LatLonShape::create_point_fields(name, p.y, p.x).map_err(lucene)?);
            }
            return Ok(());
        }
        Geometry::Point(p) => LatLonShape::create_point_fields(name, p.y, p.x).map_err(lucene)?,
        Geometry::Polygon(p) => polygon_fields(name, p)?,
        Geometry::MultiPolygon(polygons) => {
            for p in polygons {
                // ALLOC: the polygon's triangles, bounded by the document's points.
                out.extend(polygon_fields(name, p)?);
            }
            return Ok(());
        }
        Geometry::Rectangle(r) if r.min_x > r.max_x => {
            let left = lucene_box(r, r.min_x, MAX_LON)?;
            // ALLOC: two triangles a box.
            out.extend(LatLonShape::create_indexable_fields(name, &left).map_err(lucene)?);
            let right = lucene_box(r, MIN_LON, r.max_x)?;
            LatLonShape::create_indexable_fields(name, &right).map_err(lucene)?
        }
        Geometry::Rectangle(r) => {
            let polygon = lucene_box(r, r.min_x, r.max_x)?;
            LatLonShape::create_indexable_fields(name, &polygon).map_err(lucene)?
        }
    };
    // ALLOC: the geometry's triangles, bounded by the document's points.
    out.extend(fields);
    Ok(())
}

/// `LatLonShape.createIndexableFields(name, toLuceneLine(line))`.
fn line_fields(name: &str, line: &Line) -> Result<Vec<ShapeTriangle>, MappingError> {
    let lucene_line = LuceneLine::new(&line.y, &line.x).map_err(lucene)?;
    LatLonShape::create_line_fields(name, &lucene_line).map_err(lucene)
}

/// `LatLonShape.createIndexableFields(name, toLucenePolygon(polygon))`.
fn polygon_fields(name: &str, polygon: &Polygon) -> Result<Vec<ShapeTriangle>, MappingError> {
    LatLonShape::create_indexable_fields(name, &lucene_polygon(polygon)?).map_err(lucene)
}

/// A value's packed triangles, and its doc value's bytes.
type Indexed = (Vec<[u8; TRIANGLE_BYTES]>, Option<Vec<u8>>);

/// The value `json` of the `geo_shape` field `name`: `None` for a null, else
/// its packed triangles and, when the field has doc values, the doc value's
/// bytes.
fn shape(leaf: &Leaf, name: &str, json: &Json) -> Result<Option<Indexed>, MappingError> {
    // `GeoShapeFieldMapper.Builder` builds the parser from the field type's
    // orientation before it sets the mapping's, so values are always read
    // with the default (right) orientation; the mapping's orientation only
    // reaches the indexer.
    let options = Options {
        right_orientation: true,
        coerce: flag(leaf, "coerce"),
        ignore_z: flag(leaf, "ignore_z_value"),
    };
    let Some(parsed) = geometry::parse(json, options)? else {
        return Ok(None);
    };
    let prepared = geometry::prepare(&parsed, flag(leaf, "orientation"))?;
    // ALLOC: the shape's triangles, bounded by the document's points.
    let mut fields = Vec::new();
    index_shape(name, &prepared, &mut fields)?;
    let doc_value = if flag(leaf, "doc_values") {
        let field =
            LatLonShape::create_doc_value_field_from_fields(name, &fields).map_err(lucene)?;
        field.binary_value().map(std::borrow::Cow::into_owned)
    } else {
        None
    };
    // ALLOC: 28 bytes a triangle, bounded by the document's points.
    let packed = fields.iter().map(|t| *t.packed()).collect();
    Ok(Some((packed, doc_value)))
}

impl Parser<'_, '_> {
    /// A `geo_shape` field's value, read whole from `tok`, then indexed in
    /// each `copy_to` target. Its multi-fields take nothing: the Java's
    /// `addMultiFields` is a no-op.
    pub(super) fn shape_value(
        &mut self,
        leaf: &Leaf,
        full: &str,
        tok: Tok,
    ) -> Result<(), MappingError> {
        let json = self.reader.read_value(tok)?;
        self.shape_json(leaf, full, &json)?;
        self.copy_shape(leaf, full, &json)
    }

    /// The value, already read.
    pub(super) fn shape_json(
        &mut self,
        leaf: &Leaf,
        full: &str,
        json: &Json,
    ) -> Result<(), MappingError> {
        match shape(leaf, full, json) {
            Ok(None) => Ok(()),
            Ok(Some((triangles, doc_value))) => {
                // ALLOC: one value a shape of the document.
                self.out.fields.push((
                    full.to_owned(),
                    FieldValue::GeoShape {
                        triangles,
                        doc_value,
                    },
                ));
                Ok(())
            }
            Err(_) if flag(leaf, "ignore_malformed") => {
                // Once a field, as `ParseContext`'s set keeps it.
                if !self.out.ignored.iter().any(|f| f == full) {
                    // ALLOC: document parse or error path; bounded by the document's bytes (the HTTP body bound).
                    self.out.ignored.push(full.to_owned());
                }
                Ok(())
            }
            // ALLOC: error path; one message.
            Err(cause) => Err(MappingError::mapper_parsing(&format!(
                "failed to parse field [{full}] of type [geo_shape]"
            ))
            .caused_by(cause)),
        }
    }
}
