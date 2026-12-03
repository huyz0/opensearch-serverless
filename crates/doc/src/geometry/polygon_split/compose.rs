//! The decomposer's last step: each ring walked into a component, holes
//! assigned to the components that hold them, and the polygons built.

use std::collections::HashMap;

use super::super::normalize::{normalize_lat, normalize_lon};
use super::super::{Line, MappingError, Polygon};
use super::graph::{
    DATELINE, E, Graph, MAX_COORDINATE, P, by_intersection, get, intersections, invalid, key,
};
use crate::mapping::json::java_double;

/// A component's rings as points, the shell first.
pub(super) type Rings = Vec<Vec<P>>;

/// `compose`: the holes' rings, then the shells' (Java evaluates the
/// arguments in that order), the holes assigned, the polygons built.
pub(super) fn compose(
    g: &mut Graph,
    edges: &mut [E],
    holes: &[Option<E>],
    num_holes: usize,
    out: &mut Vec<Polygon>,
) -> Result<(), MappingError> {
    let hole_points = hole_rings(g, holes, num_holes)?;
    // ALLOC: one list a resulting polygon, bounded by the edges.
    let mut components: Vec<Rings> = Vec::new();
    let mut main = shells(g, edges, num_holes, &mut components)?;
    assign(g, holes, hole_points, num_holes, &mut main, &mut components)?;
    for component in &components {
        // ALLOC: one polygon a component.
        out.push(build_polygon(g, component)?);
    }
    Ok(())
}

pub(super) fn id(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// `edges`: each unvisited edge's component walked, its edges collected.
pub(super) fn shells(
    g: &mut Graph,
    edges: &[E],
    num_holes: usize,
    components: &mut Vec<Rings>,
) -> Result<Vec<E>, MappingError> {
    // ALLOC: the polygon's edges, once each.
    let mut main = Vec::with_capacity(edges.len());
    for &e in edges {
        if g.e(e).component >= 0 {
            let mut partition = [0.0; 3];
            let walk_id = 0i64
                .saturating_sub(id(components.len()))
                .saturating_sub(id(num_holes))
                .saturating_sub(1);
            let length = component(g, e, walk_id, Some(&mut main), &mut partition)?;
            let ring = coordinates(g, e, length.saturating_add(1), &partition)?;
            // ALLOC: one ring list a component.
            components.push(vec![ring]);
        }
    }
    Ok(main)
}

/// `holes`: each remaining hole's ring.
pub(super) fn hole_rings(
    g: &mut Graph,
    holes: &[Option<E>],
    num_holes: usize,
) -> Result<Vec<Vec<P>>, MappingError> {
    // ALLOC: one ring a hole.
    let mut out = Vec::with_capacity(num_holes);
    for i in 0..num_holes {
        let e = get(holes, i)?;
        let mut partition = [0.0; 3];
        let walk_id = 0i64.saturating_sub(id(i)).saturating_sub(1);
        let length = component(g, e, walk_id, None, &mut partition)?;
        out.push(coordinates(g, e, length.saturating_add(1), &partition)?);
    }
    Ok(out)
}

/// `component`: one ring walked from `edge`, shifted off the dateline,
/// marked `id`; a point met twice splits off a second ring.
pub(super) fn component(
    g: &mut Graph,
    edge: E,
    id: i64,
    mut collect: Option<&mut Vec<E>>,
    partition: &mut [f64; 3],
) -> Result<usize, MappingError> {
    let mut any = edge;
    while g.p(g.e(any).coordinate).x.abs() == DATELINE {
        g.step()?;
        any = g.next(any)?;
        if any == edge {
            break;
        }
    }
    let ax = g.p(g.e(any).coordinate).x;
    let shift = if ax > DATELINE {
        DATELINE
    } else if ax < -DATELINE {
        -DATELINE
    } else {
        0.0
    };
    let mut length = 0usize;
    let mut connected = 0usize;
    let mut split_index = 1usize;
    let mut current = edge;
    let mut prev = edge;
    // ALLOC: one entry a visited point.
    let mut visited: HashMap<(u64, u64, u64), (E, E)> = HashMap::new();
    loop {
        g.walk_step()?;
        let c = g.p(g.e(current).coordinate);
        if shift != 0.0 {
            let moved = g.point(-2.0 * shift + c.x, c.y);
            g.edge_mut(current)?.coordinate = moved;
        }
        g.edge_mut(current)?.component = id;
        if let Some(edges) = collect.as_deref_mut() {
            let here = g.p(g.e(current).coordinate);
            if let Some(&(_, first)) = visited.get(&key(&here)) {
                *partition = [here.x, here.y, here.z];
                // Java refuses a second shared point here, but the walk
                // stops at the first, so that check never fires.
                let visit_id = 0i64.saturating_sub(id);
                let temp = g.e(first).next;
                let current_next = g.e(current).next;
                g.edge_mut(first)?.next = current_next;
                let cur = g.edge_mut(current)?;
                cur.next = temp;
                cur.component = visit_id;
                loop {
                    g.step()?;
                    g.edge_mut(prev)?.component = visit_id;
                    let back = visited.get(&key(&g.p(g.e(prev).coordinate))).ok_or_else(|| {
                        MappingError::null_pointer(
                            "Cannot invoke \"org.opensearch.common.collect.Tuple.v1()\" because the return value of \"java.util.HashMap.get(Object)\" is null",
                        )
                    })?;
                    prev = back.0;
                    split_index = split_index.saturating_add(1);
                    if here == g.p(g.e(prev).coordinate) {
                        break;
                    }
                }
                connected = connected.saturating_add(1);
            } else {
                visited.insert(key(&here), (prev, current));
            }
            edges.push(current);
            prev = current;
        }
        length = length.saturating_add(1);
        if connected != 0 {
            break;
        }
        current = g.next(current)?;
        if current == edge {
            break;
        }
    }
    Ok(if split_index != 1 {
        length.saturating_sub(split_index)
    } else {
        length
    })
}

/// `coordinates`: `count` points walked from the edge after `start`; the
/// ring must close.
pub(super) fn coordinates(
    g: &mut Graph,
    start: E,
    count: usize,
    partition: &[f64; 3],
) -> Result<Vec<P>, MappingError> {
    // ALLOC: one point a ring vertex.
    let mut out = Vec::with_capacity(count);
    let mut e = start;
    for _ in 0..count {
        g.step()?;
        e = g.next(e)?;
        out.push(g.e(e).coordinate);
    }
    let first = out.first().map(|&p| g.p(p));
    let last = out.last().map(|&p| g.p(p));
    if first != last {
        let [x, y, z] = partition.map(java_double);
        // ALLOC: error path; one message.
        return Err(invalid(&if partition[2].is_nan() {
            format!("Self-intersection at or near point [{x},{y}]")
        } else {
            format!("Self-intersection at or near point [{x},{y},{z}]")
        }));
    }
    Ok(out)
}

/// `assign`: each hole given to the component whose edge is the nearest
/// south of one of its points, along that point's meridian.
pub(super) fn assign(
    g: &mut Graph,
    holes: &[Option<E>],
    hole_points: Vec<Vec<P>>,
    num_holes: usize,
    main: &mut [E],
    components: &mut [Rings],
) -> Result<(), MappingError> {
    for (i, points) in hole_points.into_iter().enumerate().take(num_holes) {
        let hole = get(holes, i)?;
        let h = g.e(hole);
        let current = g.new_edge(h.coordinate, h.next, MAX_COORDINATE)?;
        g.edge_mut(current)?.intersect = h.coordinate;
        let x = g.p(h.coordinate).x;
        let count = intersections(g, x, main)?;
        if count == 0 {
            return Err(invalid("Invalid shape: Hole is not within polygon"));
        }
        let pos = binary_search(g, main.get(..count).unwrap_or_default(), current);
        let mut shared = false;
        if let Ok(p) = pos {
            let at = main.get(p).map_or(MAX_COORDINATE, |&e| g.e(e).intersect);
            shared = g.p(at) == g.p(h.coordinate);
            if !shared {
                return Err(invalid("Invalid shape: Hole is not within polygon"));
            }
        }
        let index = match pos {
            _ if shared => 0,
            Err(0) => 0,
            Err(insertion) => insertion.saturating_sub(1),
            Ok(_) => 0,
        };
        let owner = main.get(index).map_or(-1, |&e| g.e(e).component);
        let at = 0i64
            .saturating_sub(owner)
            .saturating_sub(id(num_holes))
            .saturating_sub(1);
        let size = components.len();
        let ring_list = usize::try_from(at)
            .ok()
            .and_then(|k| components.get_mut(k))
            .ok_or_else(|| {
                // ALLOC: error path; one message.
                MappingError::index_out_of_bounds(&format!(
                    "Index {at} out of bounds for length {size}"
                ))
            })?;
        ring_list.push(points);
    }
    Ok(())
}

/// `Arrays.binarySearch` with `INTERSECTION_ORDER`: `Ok` at a match, else
/// `Err` with the insertion point.
pub(super) fn binary_search(g: &Graph, edges: &[E], key: E) -> Result<usize, usize> {
    let (mut low, mut high) = (
        0isize,
        isize::try_from(edges.len())
            .unwrap_or(isize::MAX)
            .saturating_sub(1),
    );
    while low <= high {
        let mid = low.saturating_add(high) / 2;
        let at = usize::try_from(mid).unwrap_or(0);
        match edges.get(at).map(|&e| by_intersection(g, e, key)) {
            Some(std::cmp::Ordering::Less) => low = mid.saturating_add(1),
            Some(std::cmp::Ordering::Greater) => high = mid.saturating_sub(1),
            _ => return Ok(at),
        }
    }
    Err(usize::try_from(low).unwrap_or(0))
}

/// `buildPolygon`: the shell's longitudes kept at -180 for the tessellator,
/// the holes' normalized.
pub(super) fn build_polygon(g: &Graph, rings: &[Vec<P>]) -> Result<Polygon, MappingError> {
    let line = |ring: &[P], lon: &dyn Fn(f64) -> f64| {
        let (x, y): (Vec<f64>, Vec<f64>) = ring
            .iter()
            .map(|&p| {
                let p = g.p(p);
                (lon(p.x), normalize_lat(p.y))
            })
            .unzip();
        Line::ring(x, y, None)
    };
    let mut rings = rings.iter();
    let shell = rings.next().map(Vec::as_slice).unwrap_or_default();
    let holes = rings
        .map(|r| line(r, &normalize_lon))
        .collect::<Result<Vec<_>, _>>()?;
    let shell = line(shell, &|x: f64| {
        if x.abs() > DATELINE {
            normalize_lon(x)
        } else {
            x
        }
    })?;
    Polygon::new(shell, holes)
}
