//! The PPL window commands, computed in memory over the rows of one search page.

use std::cmp::Ordering;

use serde_json::{Value, json};

use crate::Error;
use crate::ast::{Frame, Ranking, Window};
use crate::result::dig;

/// What a window command needs to run: the windows, the row cap, the `head` after them.
#[derive(Debug, Clone)]
pub(crate) struct Spec {
    pub(crate) windows: Vec<Window>,
    /// The most rows a result may have; a search answer past it is refused. `None` when an
    /// explicit `head` before the command already bounds the rows.
    pub(crate) cap: Option<usize>,
    pub(crate) after: Option<(u64, u64)>,
}

/// The rows kept, in output order, and each window's value for every kept row.
pub(crate) struct Out {
    /// Index into the hits, per output row.
    pub(crate) hits: Vec<usize>,
    /// `values[w][r]` is window `w` at output row `r`.
    pub(crate) values: Vec<Vec<Value>>,
}

fn number(src: &Value, field: &Option<String>) -> Option<Value> {
    let v = dig(src, field.as_deref()?)?;
    (v.is_number()).then(|| v.clone())
}

fn total(vals: &[&Value]) -> Option<Value> {
    if vals.is_empty() {
        return None;
    }
    if vals.iter().all(|v| v.is_i64()) {
        let mut sum: i64 = 0;
        for v in vals {
            sum = sum.checked_add(v.as_i64()?)?;
        }
        return Some(json!(sum));
    }
    Some(json!(vals.iter().filter_map(|v| v.as_f64()).sum::<f64>()))
}

fn extreme(vals: &[&Value], max: bool) -> Value {
    let mut best: Option<&Value> = None;
    for v in vals {
        let better = best.is_none_or(|b| {
            let o = v
                .as_f64()
                .partial_cmp(&b.as_f64())
                .unwrap_or(Ordering::Equal);
            if max {
                o == Ordering::Greater
            } else {
                o == Ordering::Less
            }
        });
        if better {
            best = Some(v);
        }
    }
    best.cloned().unwrap_or(Value::Null)
}

/// One aggregate over the rows `rows` of `srcs`.
fn fold(w: &Window, srcs: &[&Value], rows: &[usize]) -> Value {
    if w.field.is_none() {
        return json!(rows.len());
    }
    let vals: Vec<Value> = rows
        .iter()
        .filter_map(|r| number(srcs.get(*r)?, &w.field))
        .collect();
    let refs: Vec<&Value> = vals.iter().collect();
    match w.func.as_str() {
        "count" => json!(refs.len()),
        "sum" => total(&refs).unwrap_or(Value::Null),
        "avg" | "sma" => {
            if refs.is_empty() {
                return Value::Null;
            }
            let sum: f64 = refs.iter().filter_map(|v| v.as_f64()).sum();
            // ALLOC: none; a count of rows converted to a float.
            json!(sum / refs.len() as f64)
        }
        "min" => extreme(&refs, false),
        _ => extreme(&refs, true),
    }
}

fn key(src: &Value, by: &Option<String>) -> Value {
    by.as_deref()
        .and_then(|b| dig(src, b))
        .cloned()
        .unwrap_or(Value::Null)
}

fn order(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Null, Value::Null) => Ordering::Equal,
        (Value::Null, _) => Ordering::Less,
        (_, Value::Null) => Ordering::Greater,
        (Value::String(x), Value::String(y)) => x.cmp(y),
        _ => a
            .as_f64()
            .partial_cmp(&b.as_f64())
            .unwrap_or(Ordering::Equal),
    }
}

/// Runs the windows over `hits` (the search answer's hits).
///
/// # Errors
///
/// A result with more rows than the cap.
pub(crate) fn run(spec: &Spec, hits: &[Value]) -> Result<Out, Error> {
    if spec.cap.is_some_and(|c| hits.len() > c) {
        return Err(Error::unsupported(
            "a window command needs the whole result within one page of rows; add a where or a head before it",
        ));
    }
    let null = Value::Null;
    let srcs: Vec<&Value> = hits
        .iter()
        .map(|h| h.get("_source").unwrap_or(&null))
        .collect();
    // A trendline looks only at the rows that have its field.
    let mut keep: Vec<usize> = (0..srcs.len()).collect();
    for w in &spec.windows {
        if matches!(w.frame, Frame::Trend(_)) {
            keep.retain(|r| srcs.get(*r).is_some_and(|s| number(s, &w.field).is_some()));
        }
    }
    // An eventstats with a `by` lists its rows group by group, a missing key first.
    if let Some(by) = spec.windows.iter().find_map(|w| w.by.clone()) {
        let by = Some(by);
        keep.sort_by(|a, b| order(&key(srcs[*a], &by), &key(srcs[*b], &by)));
    }
    // Each kept row's group, as the run of rows with its key: sorted, so the runs are contiguous.
    let by = spec.windows.iter().find_map(|w| w.by.clone());
    let mut runs: Vec<(usize, usize)> = Vec::with_capacity(keep.len());
    let mut first = 0;
    for p in 0..keep.len() {
        let last = keep.get(p.saturating_add(1)).is_none_or(|n| {
            order(&key(srcs[keep[p]], &by), &key(srcs[*n], &by)) != Ordering::Equal
        });
        if last {
            let end = p.saturating_add(1);
            runs.extend(std::iter::repeat_n((first, end), end.saturating_sub(first)));
            first = end;
        }
    }
    let mut values: Vec<Vec<Value>> = Vec::new();
    for w in &spec.windows {
        let mut col = Vec::with_capacity(keep.len());
        for p in 0..keep.len() {
            if let Frame::Rank(kind) = w.frame {
                let first = runs.get(p).map_or(p, |r| r.0);
                let place = p.saturating_sub(first).saturating_add(1);
                let tied = p > first
                    && w.order.as_ref().is_some_and(|(f, _)| {
                        let f = Some(f.clone());
                        order(
                            &key(srcs[keep[p]], &f),
                            &key(srcs[keep[p.saturating_sub(1)]], &f),
                        ) == Ordering::Equal
                    });
                // A partition starts again at 1.
                let before = if p > first {
                    col.last().and_then(Value::as_u64).unwrap_or(0)
                } else {
                    0
                };
                col.push(json!(match (kind, tied) {
                    (Ranking::RowNumber, _) | (Ranking::Rank, false) => place as u64,
                    (_, true) => before,
                    (Ranking::Dense, false) => before.saturating_add(1),
                }));
                continue;
            }
            let lo = |n: usize| p.saturating_sub(n.saturating_sub(1));
            let rows: Vec<usize> = match w.frame {
                Frame::Trend(n) => {
                    if p.saturating_add(1) < n {
                        col.push(Value::Null);
                        continue;
                    }
                    keep[lo(n)..=p].to_vec()
                }
                Frame::Stream(None) => keep[..=p].to_vec(),
                Frame::Stream(Some(n)) => keep[lo(n)..=p].to_vec(),
                Frame::Rank(_) => Vec::new(),
                Frame::Running => {
                    let (a, b) = runs.get(p).copied().unwrap_or((p, p.saturating_add(1)));
                    let f = w.order.as_ref().map(|(f, _)| f.clone());
                    // The peers after this row: the run's rows with an equal order key.
                    let mut end = p.saturating_add(1);
                    while end < b
                        && order(&key(srcs[keep[end]], &f), &key(srcs[keep[p]], &f))
                            == Ordering::Equal
                    {
                        end = end.saturating_add(1);
                    }
                    keep[a..end].to_vec()
                }
                Frame::Event => {
                    let (a, b) = runs.get(p).copied().unwrap_or((p, p.saturating_add(1)));
                    keep[a..b].to_vec()
                }
            };
            col.push(fold(w, &srcs, &rows));
        }
        values.push(col);
    }
    let (from, take) = spec.after.map_or((0, usize::MAX), |(o, n)| {
        (
            usize::try_from(o).unwrap_or(usize::MAX),
            usize::try_from(n).unwrap_or(usize::MAX),
        )
    });
    let range = from.min(keep.len())..from.saturating_add(take).min(keep.len());
    Ok(Out {
        hits: keep[range.clone()].to_vec(),
        values: values
            .into_iter()
            .map(|c| c[range.clone()].to_vec())
            .collect(),
    })
}

/// The type of a window's column.
///
/// # Errors
///
/// A field that is not mapped or not numeric.
pub(crate) fn column_type(w: &Window, mapping: &crate::mapping::Mapping) -> Result<String, Error> {
    if matches!(w.frame, Frame::Rank(_)) {
        return Ok("integer".to_owned());
    }
    let Some(field) = &w.field else {
        return Ok("long".to_owned());
    };
    let ty = crate::plan::lookup(mapping, field)?.sql_type().to_owned();
    let whole = matches!(ty.as_str(), "integer" | "long" | "short" | "byte");
    if !whole && !matches!(ty.as_str(), "double" | "float") {
        return Err(Error::unsupported("a window command reads a numeric field"));
    }
    Ok(match w.func.as_str() {
        "count" => "long".to_owned(),
        "sum" if whole && w.sql => ty,
        "sum" if whole => "long".to_owned(),
        "sum" | "avg" | "sma" => "double".to_owned(),
        _ => ty,
    })
}

/// The window spec of a select, with the fields its windows read added to `includes`.
///
/// # Errors
///
/// A mix of window kinds, or a `by` field that is not mapped.
pub(crate) fn spec(
    sel: &crate::ast::Select,
    mapping: &crate::mapping::Mapping,
    size_limit: usize,
    includes: &mut Vec<Value>,
) -> Result<Option<Spec>, Error> {
    let Some(first) = sel.windows.first() else {
        return Ok(None);
    };
    let kind = |w: &Window| std::mem::discriminant(&w.frame);
    if first.sql {
        let order = sel.windows.iter().find_map(|w| w.order.as_ref());
        if sel
            .windows
            .iter()
            .any(|w| w.by != first.by || w.order.as_ref().is_some_and(|o| Some(o) != order))
        {
            return Err(Error::unsupported(
                "window functions of one statement need the same PARTITION BY and ORDER BY",
            ));
        }
    } else if sel.windows.iter().any(|w| kind(w) != kind(first)) {
        return Err(Error::unsupported(
            "trendline, streamstats and eventstats cannot be mixed yet",
        ));
    }
    for w in &sel.windows {
        for f in w
            .field
            .iter()
            .chain(w.by.iter())
            .chain(w.order.as_ref().map(|o| &o.0))
        {
            crate::plan::lookup(mapping, f)?;
            let f = Value::String(f.clone());
            if !includes.contains(&f) {
                includes.push(f);
            }
        }
    }
    Ok(Some(Spec {
        windows: sel.windows.clone(),
        cap: sel.limit.is_none().then_some(size_limit),
        after: sel.after,
    }))
}

/// The sort a SQL window wants of the search: its partition, then its order, a missing value
/// first when ascending and last when descending; `None` for a PPL window or an empty `OVER ()`.
///
/// # Errors
///
/// A sort field that is not mapped, or a text field with no keyword form.
pub(crate) fn sort_keys(
    sel: &crate::ast::Select,
    mapping: &crate::mapping::Mapping,
) -> Result<Vec<Value>, Error> {
    let Some(w) = sel.windows.first().filter(|w| w.sql) else {
        return Ok(Vec::new());
    };
    let mut keys = Vec::new();
    let steps = w.by.iter().map(|f| (f, false)).chain(
        sel.windows
            .iter()
            .find_map(|w| w.order.as_ref())
            .map(|(f, d)| (f, *d)),
    );
    for (field, desc) in steps {
        let f = crate::plan::lookup(mapping, field)?;
        let name = crate::plan::exact_name(field, f, "sort on")?;
        keys.push(json!({name: {
            "order": if desc { "desc" } else { "asc" },
            "missing": if desc { "_last" } else { "_first" },
        }}));
    }
    Ok(keys)
}
