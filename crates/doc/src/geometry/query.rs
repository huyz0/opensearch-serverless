//! The decomposers as the `geo_shape` query's processors call them
//! (`VectorGeoShapeQueryProcessor`, `VectorGeoPointShapeQueryProcessor`):
//! a query's lines and polygons cut at the antimeridian, then made Lucene's
//! by `GeoShapeUtils.toLuceneLine` and `toLucenePolygon`. A query's
//! polygons are always read with the right orientation.

use lucene_util::geo::{Line as LuceneLine, Polygon as LucenePolygon};

use super::line_split::split_lines;
use super::polygon_split::split_polygons;
use super::{Line, MappingError, Polygon};

/// A Lucene refusal, as the `IllegalArgumentException` it is in Java.
pub(crate) fn lucene(e: impl std::fmt::Display) -> MappingError {
    // ALLOC: error path; one message.
    MappingError::illegal_argument(&e.to_string())
}

/// `GeoShapeUtils.toLucenePolygon(Polygon)`.
pub(crate) fn lucene_polygon(polygon: &Polygon) -> Result<LucenePolygon, MappingError> {
    let holes = polygon
        .holes
        .iter()
        .map(|h| LucenePolygon::new(&h.y, &h.x, Vec::new()).map_err(lucene))
        .collect::<Result<Vec<_>, _>>()?;
    LucenePolygon::new(&polygon.shell.y, &polygon.shell.x, holes).map_err(lucene)
}

/// `GeoLineDecomposer.decomposeMultiLine` (or `decomposeLine` of one), each
/// piece `toLuceneLine`.
///
/// # Errors
/// The decomposer's refusal of a line wrapping the globe without bound, and
/// Lucene's of a piece.
pub fn query_lines(lines: &[Line]) -> Result<Vec<LuceneLine>, MappingError> {
    // ALLOC: one line a piece, bounded by the query's points.
    let mut pieces = Vec::new();
    split_lines(lines, &mut pieces)?;
    pieces
        .iter()
        .map(|l| LuceneLine::new(&l.y, &l.x).map_err(lucene))
        .collect()
}

/// `GeoPolygonDecomposer.decomposeMultiPolygon(polygons, true, ..)` (or
/// `decomposePolygon` of one), each piece `toLucenePolygon`.
///
/// # Errors
/// The decomposer's refusals of a malformed polygon, and Lucene's of a
/// piece.
pub fn query_polygons(polygons: &[Polygon]) -> Result<Vec<LucenePolygon>, MappingError> {
    // ALLOC: one polygon a piece, bounded by the query's points.
    let mut pieces = Vec::new();
    split_polygons(polygons, true, &mut pieces)?;
    pieces.iter().map(lucene_polygon).collect()
}
