//! `GeoPolygonDecomposer`: a polygon cut along the antimeridian into the
//! polygons Lucene can tessellate, holes given to the piece that holds them.
//!
//! Java builds a linked graph of `Edge` objects and compares points both by
//! value (`equals`) and by identity (`!=`), and the identities decide how
//! crossings are joined. Here points and edges live in arenas and are named
//! by index, so an identity comparison is an index comparison: a point is a
//! new index exactly where Java makes a new `Point`.

use std::collections::HashSet;

mod compose;
mod graph;

use lucene_util::geo::GeoUtils;

use super::{Line, MappingError, Point, Polygon};
use crate::mapping::json::java_double;
use compose::compose;
use graph::{
    DATELINE, E, Graph, MAX_COORDINATE, get, intersections, invalid, key, set, unlinked, wkt,
};

/// `decomposeMultiPolygon` and `decomposePolygon`.
pub(super) fn split_polygons<'a>(
    polygons: impl IntoIterator<Item = &'a Polygon>,
    orientation: bool,
    out: &mut Vec<Polygon>,
) -> Result<(), MappingError> {
    for polygon in polygons {
        split_polygon(polygon, orientation, out)?;
    }
    Ok(())
}

/// `decomposePolygon`.
fn split_polygon(
    polygon: &Polygon,
    orientation: bool,
    out: &mut Vec<Polygon>,
) -> Result<(), MappingError> {
    if polygon.is_empty() {
        return Ok(());
    }
    let mut num_edges = polygon.shell.len().saturating_sub(1);
    for hole in &polygon.holes {
        num_edges = num_edges.saturating_add(hole.len().saturating_sub(1));
        validate_hole(&polygon.shell, hole)?;
    }
    let mut g = Graph {
        // ALLOC: the points of the polygon, its crossings and shifts.
        points: vec![Point::new(f64::INFINITY, f64::INFINITY, f64::NAN)],
        // ALLOC: one edge a polygon edge, and its crossings.
        edges: Vec::with_capacity(num_edges),
        steps: 0,
        // Each walk visits each edge a bounded number of times; a graph
        // that needs more never closes.
        limit: num_edges
            .saturating_add(8)
            .saturating_mul(num_edges.saturating_add(8))
            .saturating_mul(16),
        walked: 0,
    };
    // ALLOC: one slot a polygon edge.
    let mut edges: Vec<Option<E>> = vec![None; num_edges];
    // ALLOC: one slot a hole.
    let mut holes: Vec<Option<E>> = vec![None; polygon.holes.len()];
    let mut translated = false;
    let mut offset = create_edges(
        &mut g,
        0,
        orientation,
        &polygon.shell,
        &mut edges,
        0,
        &mut translated,
    )?;
    for (i, hole) in polygon.holes.iter().enumerate() {
        let component = i64::try_from(i.saturating_add(1)).unwrap_or(i64::MAX);
        let length = create_edges(
            &mut g,
            component,
            orientation,
            hole,
            &mut edges,
            offset,
            &mut translated,
        )?;
        if let Some(slot) = holes.get_mut(i) {
            *slot = edges.get(offset).copied().flatten();
        }
        offset = offset.saturating_add(length);
    }
    let mut edges: Vec<E> = edges
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or_else(unlinked)?;
    let mut num_holes = holes.len();
    let n = intersections(&mut g, DATELINE, &mut edges)?;
    num_holes = merge(&mut g, &edges, n, &mut holes, num_holes)?;
    let n = intersections(&mut g, -DATELINE, &mut edges)?;
    num_holes = merge(&mut g, &edges, n, &mut holes, num_holes)?;
    compose(&mut g, &mut edges, &holes, num_holes, out)
}

/// `validateHole`: a hole may share at most one point with its shell.
fn validate_hole(shell: &Line, hole: &Line) -> Result<(), MappingError> {
    let points = |l: &Line| -> HashSet<(u64, u64, u64)> {
        (0..l.len())
            .map(|i| {
                let at = |v: &[f64]| v.get(i).copied().unwrap_or(f64::NAN);
                key(&Point::new(at(&l.x), at(&l.y), f64::NAN))
            })
            .collect()
    };
    let interior = points(hole);
    if points(shell).intersection(&interior).count() >= 2 {
        return Err(MappingError::illegal_argument(
            "Invalid polygon, interior cannot share more than one point with the exterior",
        ));
    }
    Ok(())
}

/// `createEdges`: a ring's edges at `offset`; returns how many.
fn create_edges(
    g: &mut Graph,
    component: i64,
    orientation: bool,
    ring_line: &Line,
    edges: &mut [Option<E>],
    offset: usize,
    translated: &mut bool,
) -> Result<usize, MappingError> {
    let direction = (component == 0) ^ orientation;
    // ALLOC: the ring's points.
    let mut points: Vec<(f64, f64)> = ring_line
        .x
        .iter()
        .copied()
        .zip(ring_line.y.iter().copied())
        .collect();
    let length = points.len().saturating_sub(1);
    ring(
        g,
        component,
        direction,
        !orientation,
        &mut points,
        edges,
        offset,
        length,
        translated,
    )?;
    Ok(length)
}

/// `ring`: the ring's orientation found, the ring moved across the dateline
/// where Java moves it, then its edges.
#[allow(clippy::too_many_arguments)]
fn ring(
    g: &mut Graph,
    component: i64,
    direction: bool,
    handedness: bool,
    points: &mut [(f64, f64)],
    edges: &mut [Option<E>],
    offset: usize,
    length: usize,
    translated: &mut bool,
) -> Result<(), MappingError> {
    let mut orientation = ring_orientation(points, length)?;
    let (min_x, max_x) = range(points, length);
    let rng = max_x - min_x;
    let incorrect = component == 0 && handedness != orientation;
    if (incorrect && (rng > DATELINE && rng != 2.0 * DATELINE)) || (*translated && component != 0) {
        for p in points.iter_mut() {
            if p.0 < 0.0 {
                p.0 += 2.0 * DATELINE;
            }
        }
        if component == 0 {
            *translated = true;
        }
        if component == 0 || handedness == orientation {
            orientation = !orientation;
        }
    }
    concat(
        g,
        component,
        direction ^ orientation,
        points,
        edges,
        offset,
        length,
    )
}

/// `getOrientation`: the turn at the southernmost, then westernmost, point.
fn ring_orientation(points: &[(f64, f64)], length: usize) -> Result<bool, MappingError> {
    let at = |i: usize| points.get(i).copied().unwrap_or((f64::NAN, f64::NAN));
    let mut top = 0usize;
    for i in 1..length {
        let (p, t) = (at(i), at(top));
        if p.1 < t.1 || (p.1 == t.1 && p.0 < t.0) {
            top = i;
        }
    }
    let modulo = |v: usize| v.checked_rem(length).unwrap_or(0);
    let prev = modulo(top.saturating_add(length).saturating_sub(1));
    let next = modulo(top.saturating_add(1));
    let (a, b, c) = (at(prev), at(top), at(next));
    let sign = GeoUtils::orient(a.0, a.1, b.0, b.1, c.0, c.1);
    if sign == 0 {
        // ALLOC: error path; one message.
        return Err(invalid(&format!(
            "Cannot determine orientation: edges adjacent to ({},{}) coincide",
            java_double(b.0),
            java_double(b.1)
        )));
    }
    Ok(sign < 0)
}

/// `range`'s longitudes: the first point, then the ring's others.
fn range(points: &[(f64, f64)], length: usize) -> (f64, f64) {
    let first = points.first().map_or(f64::NAN, |p| p.0);
    let (mut min_x, mut max_x) = (first, first);
    for p in points.iter().take(length).skip(1) {
        if p.0 < min_x {
            min_x = p.0;
        }
        if p.0 > max_x {
            max_x = p.0;
        }
    }
    (min_x, max_x)
}

/// `concat`: the ring's edges, linked forward or backward.
fn concat(
    g: &mut Graph,
    component: i64,
    direction: bool,
    points: &[(f64, f64)],
    edges: &mut [Option<E>],
    offset: usize,
    length: usize,
) -> Result<(), MappingError> {
    let at = |i: usize| points.get(i).copied().unwrap_or((f64::NAN, f64::NAN));
    let slot = |i: usize| offset.saturating_add(i);
    let (x0, y0) = at(0);
    let p0 = g.point(x0, y0);
    let first = g.new_edge(p0, None, MAX_COORDINATE)?;
    set(edges, slot(0), first);
    for i in 1..length {
        let (x, y) = at(i);
        let next_point = g.point(x, y);
        let prev = get(edges, slot(i.saturating_sub(1)))?;
        if direction {
            let e = g.new_edge(next_point, Some(prev), MAX_COORDINATE)?;
            g.edge_mut(e)?.component = component;
            set(edges, slot(i), e);
        } else if g.p(g.e(prev).coordinate) != g.p(next_point) {
            let e = g.new_edge(next_point, None, MAX_COORDINATE)?;
            set(edges, slot(i), e);
            let p = g.edge_mut(prev)?;
            p.next = Some(e);
            p.component = component;
        } else {
            // ALLOC: error path; one message.
            return Err(invalid(&format!(
                "Provided shape has duplicate consecutive coordinates at: ({})",
                wkt(&g.p(next_point))
            )));
        }
    }
    let last = get(edges, slot(length.saturating_sub(1)))?;
    let first = get(edges, slot(0))?;
    let (from, to) = if direction {
        (first, last)
    } else {
        (last, first)
    };
    g.set_next(from, to)?;
    g.edge_mut(from)?.component = component;
    Ok(())
}

/// `merge`: the crossings, taken pairwise, joined along the dateline; a
/// hole joined to its shell stops being a hole.
fn merge(
    g: &mut Graph,
    edges: &[E],
    length: usize,
    holes: &mut [Option<E>],
    mut num_holes: usize,
) -> Result<usize, MappingError> {
    let mut i = 0usize;
    while i < length {
        let pick = |k: usize| {
            edges.get(k).copied().ok_or_else(|| {
                MappingError::array_index_out_of_bounds(
                    i64::try_from(k).unwrap_or(i64::MAX),
                    edges.len(),
                )
            })
        };
        let (e1, e2) = (pick(i)?, pick(i.saturating_add(1))?);
        let component = g.e(e2).component;
        if component > 0 {
            // A hole met a second time takes the count below zero, and Java
            // reads `holes[-1]` before it writes.
            num_holes = num_holes
                .checked_sub(1)
                .ok_or_else(|| MappingError::array_index_out_of_bounds(-1, holes.len()))?;
            let moved = holes.get(num_holes).copied().flatten();
            let at = component.saturating_sub(1);
            let len = holes.len();
            let slot = usize::try_from(at)
                .ok()
                .and_then(|k| holes.get_mut(k))
                .ok_or_else(|| MappingError::array_index_out_of_bounds(at, len))?;
            *slot = moved;
            if let Some(slot) = holes.get_mut(num_holes) {
                *slot = None;
            }
        }
        let (a, b) = (g.e(e1), g.e(e2));
        if a.intersect != MAX_COORDINATE && b.intersect != MAX_COORDINATE {
            let a_next = g.next(e1)?;
            let a_next_next = g.next(a_next)?;
            let on_dateline = g.p(g.e(a_next_next).coordinate) == g.p(b.coordinate)
                && g.p(g.e(a_next).coordinate).x.abs() == DATELINE
                && g.p(b.coordinate).x.abs() == DATELINE;
            if !on_dateline {
                connect(g, e1, e2)?;
            }
        }
        i = i.saturating_add(2);
    }
    Ok(num_holes)
}

/// `connect`: two crossings joined by a pair of edges along the dateline,
/// the edges made in Java's order.
fn connect(g: &mut Graph, input: E, out: E) -> Result<(), MappingError> {
    let (i, o) = (g.e(input), g.e(out));
    let i_next = g.next(input)?;
    let o_next = g.next(out)?;
    if i.intersect != g.e(i_next).coordinate {
        let e1 = g.new_edge(i.intersect, Some(i_next), MAX_COORDINATE)?;
        if o.intersect != g.e(o_next).coordinate {
            let e2 = g.new_edge(o.intersect, Some(o_next), MAX_COORDINATE)?;
            let n = g.new_edge(i.intersect, Some(e2), i.intersect)?;
            g.edge_mut(input)?.next = Some(n);
        } else {
            let n = g.new_edge(i.intersect, Some(o_next), i.intersect)?;
            g.edge_mut(input)?.next = Some(n);
        }
        let n = g.new_edge(o.intersect, Some(e1), o.intersect)?;
        g.edge_mut(out)?.next = Some(n);
    } else if i_next != out && i.coordinate != o.intersect {
        let e2 = g.new_edge(o.intersect, Some(i_next), o.intersect)?;
        if o.intersect != g.e(o_next).coordinate {
            let e1 = g.new_edge(o.intersect, Some(o_next), MAX_COORDINATE)?;
            let n = g.new_edge(i.intersect, Some(e1), i.intersect)?;
            g.edge_mut(input)?.next = Some(n);
        } else {
            let n = g.new_edge(i.intersect, Some(o_next), i.intersect)?;
            g.edge_mut(input)?.next = Some(n);
        }
        g.edge_mut(out)?.next = Some(e2);
    }
    Ok(())
}
