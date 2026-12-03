//! The decomposer's graph: points and edges in arenas, named by index, and
//! the crossings of a meridian.

use super::super::{MappingError, Point, java_compare};
use crate::mapping::json::java_double;

pub(super) const DATELINE: f64 = 180.0;

/// A point by identity: an index into [`Graph::points`].
pub(super) type P = usize;
/// An edge by identity: an index into [`Graph::edges`].
pub(super) type E = usize;

/// `Edge.MAX_COORDINATE`, the one point every unset intersection shares.
pub(super) const MAX_COORDINATE: P = 0;

/// `Edge`.
#[derive(Clone, Copy, Debug)]
pub(super) struct Edge {
    pub(super) coordinate: P,
    pub(super) next: Option<E>,
    pub(super) intersect: P,
    pub(super) component: i64,
}

/// The points and edges, each named by its index.
pub(super) struct Graph {
    pub(super) points: Vec<Point>,
    pub(super) edges: Vec<Edge>,
    /// Each operation that walks the graph counts here, so a malformed graph
    /// fails instead of looping.
    pub(super) steps: usize,
    pub(super) limit: usize,
    /// The ring walks' steps, each of which may add a shifted point and a
    /// visited entry; bounded linearly in the edges so memory stays linear
    /// when `limit` allows quadratic time.
    pub(super) walked: usize,
}

/// `Point.toString`: the point as WKT. The graph's points have no altitude.
pub(super) fn wkt(p: &Point) -> String {
    // ALLOC: error path; one message.
    format!("POINT ({} {})", java_double(p.x), java_double(p.y))
}

/// A key for `Point.hashCode` and `equals`.
pub(super) fn key(p: &Point) -> (u64, u64, u64) {
    let bits = |v: f64| {
        if v.is_nan() {
            0x7ff8_0000_0000_0000
        } else {
            v.to_bits()
        }
    };
    (bits(p.x), bits(p.y), bits(p.z))
}

pub(super) fn invalid(reason: &str) -> MappingError {
    MappingError::invalid_shape(reason)
}

pub(super) fn duplicate(p: &Point) -> MappingError {
    // ALLOC: error path; one message.
    invalid(&format!(
        "Provided shape has duplicate consecutive coordinates at: {}",
        wkt(p)
    ))
}

impl Graph {
    pub(super) fn point(&mut self, x: f64, y: f64) -> P {
        // ALLOC: one point a vertex, crossing or shift, bounded by the polygon's points.
        self.points.push(Point::new(x, y, f64::NAN));
        self.points.len().saturating_sub(1)
    }

    pub(super) fn p(&self, p: P) -> Point {
        self.points.get(p).copied().unwrap_or(Point::EMPTY)
    }

    pub(super) fn e(&self, e: E) -> Edge {
        self.edges.get(e).copied().unwrap_or(Edge {
            coordinate: MAX_COORDINATE,
            next: None,
            intersect: MAX_COORDINATE,
            component: -1,
        })
    }

    pub(super) fn edge_mut(&mut self, e: E) -> Result<&mut Edge, MappingError> {
        self.edges
            .get_mut(e)
            .ok_or_else(|| MappingError::illegal_state("edge out of range"))
    }

    /// The edge after `e`; Java's `NullPointerException` where it has none.
    pub(super) fn next(&self, e: E) -> Result<E, MappingError> {
        self.e(e).next.ok_or_else(unlinked)
    }

    pub(super) fn step(&mut self) -> Result<(), MappingError> {
        self.steps = self.steps.saturating_add(1);
        if self.steps > self.limit {
            return Err(invalid("the polygon's edges do not close"));
        }
        Ok(())
    }

    /// One step of a ring walk: a step, and at most sixteen of them an edge
    /// over all the walks, since each walk step can allocate.
    pub(super) fn walk_step(&mut self) -> Result<(), MappingError> {
        self.step()?;
        self.walked = self.walked.saturating_add(1);
        let bound = self.edges.len().saturating_add(8).saturating_mul(16);
        if self.walked > bound {
            return Err(invalid("the polygon's edges do not close"));
        }
        Ok(())
    }

    /// `new Edge(coordinate, next, intersection)`: `setNext` refuses an edge
    /// to its own point.
    pub(super) fn new_edge(
        &mut self,
        coordinate: P,
        next: Option<E>,
        intersect: P,
    ) -> Result<E, MappingError> {
        let mut edge = Edge {
            coordinate,
            next: None,
            intersect,
            component: -1,
        };
        if let Some(n) = next {
            let to = self.e(n);
            if self.p(coordinate) == self.p(to.coordinate) {
                return Err(duplicate(&self.p(coordinate)));
            }
            edge.next = Some(n);
            edge.component = to.component;
        }
        // ALLOC: one edge a polygon edge or crossing, bounded by the polygon's points.
        self.edges.push(edge);
        Ok(self.edges.len().saturating_sub(1))
    }

    /// `setNext`.
    pub(super) fn set_next(&mut self, e: E, next: E) -> Result<(), MappingError> {
        let (from, to) = (self.e(e).coordinate, self.e(next).coordinate);
        if self.p(from) == self.p(to) {
            return Err(duplicate(&self.p(from)));
        }
        self.edge_mut(e)?.next = Some(next);
        Ok(())
    }
}

/// `position`: the point `t` of the way from `p1` to `p2`; `p2` itself at 1.
pub(super) fn position(g: &mut Graph, p1: P, p2: P, t: f64) -> P {
    // Java returns `p1` itself at 0, but no crossing is at 0.
    if t == 1.0 {
        p2
    } else {
        let (a, b) = (g.p(p1), g.p(p2));
        g.point(a.x + t * (b.x - a.x), a.y + t * (b.y - a.y))
    }
}

pub(super) fn set(edges: &mut [Option<E>], i: usize, e: E) {
    if let Some(slot) = edges.get_mut(i) {
        *slot = Some(e);
    }
}

pub(super) fn get(edges: &[Option<E>], i: usize) -> Result<E, MappingError> {
    edges.get(i).copied().flatten().ok_or_else(unlinked)
}

/// An edge with no next, or a slot with no edge: Java's
/// `NullPointerException`, which no ring the parsers build reaches.
pub(super) fn unlinked() -> MappingError {
    MappingError::null_pointer("Cannot read field \"coordinate\" because \"next\" is null")
}

/// `intersection`: where an edge from `p1x` to `p2x` meets `dateline`, its
/// start excluded and its end included.
pub(super) fn crossing(p1x: f64, p2x: f64, dateline: f64) -> Option<f64> {
    if p1x == p2x && p1x != dateline {
        None
    } else if p1x == p2x && p1x == dateline {
        Some(1.0)
    } else {
        let t = (dateline - p1x) / (p2x - p1x);
        if t > 1.0 || t <= 0.0 || t.is_nan() {
            None
        } else {
            Some(t)
        }
    }
}

/// `INTERSECTION_ORDER`: by the intersection's latitude.
pub(super) fn by_intersection(g: &Graph, a: E, b: E) -> std::cmp::Ordering {
    java_compare(g.p(g.e(a).intersect).y, g.p(g.e(b).intersect).y)
}

/// `intersections`: each edge's crossing of `dateline`, then the edges sorted
/// by it (stably, as `Arrays.sort` sorts objects); returns how many cross.
pub(super) fn intersections(
    g: &mut Graph,
    dateline: f64,
    edges: &mut [E],
) -> Result<usize, MappingError> {
    let mut count = 0usize;
    for &e in edges.iter() {
        let edge = g.e(e);
        let next = g.next(e)?;
        let (p1, p2) = (edge.coordinate, g.e(next).coordinate);
        g.edge_mut(e)?.intersect = MAX_COORDINATE;
        if let Some(t) = crossing(g.p(p1).x, g.p(p2).x, dateline) {
            let at = position(g, p1, p2, t);
            g.edge_mut(e)?.intersect = at;
            count = count.saturating_add(1);
        }
    }
    edges.sort_by(|&a, &b| by_intersection(g, a, b));
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(limit: usize) -> Graph {
        Graph {
            points: Vec::new(),
            edges: Vec::new(),
            steps: 0,
            limit,
            walked: 0,
        }
    }

    #[test]
    fn step_refuses_past_its_limit() {
        let mut g = graph(2);
        assert!(g.step().is_ok());
        assert!(g.step().is_ok());
        let err = g.step().err().map(|e| e.to_string()).unwrap_or_default();
        assert!(err.contains("the polygon's edges do not close"), "{err}");
    }

    #[test]
    fn walk_step_refuses_past_sixteen_an_edge() {
        let mut g = graph(usize::MAX);
        for _ in 0..128 {
            assert!(g.walk_step().is_ok());
        }
        let err = g
            .walk_step()
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("the polygon's edges do not close"), "{err}");
    }
}
