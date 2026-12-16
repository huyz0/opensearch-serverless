//! A PPL `join` or `lookup`: two searches of one page each and a hash join in memory.

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::ast::{Item, Select, Side};
use crate::plan::{Column, Plan, Shape, Source, lookup, plan, ppl_type};
use crate::{Error, Mapping};

/// Where an output column's value comes from.
#[derive(Debug, Clone)]
enum Pick {
    /// The left row's column at this position.
    Left(usize),
    /// This field of the matching right document.
    Right(String),
    /// The right document's field when a row matched, else the left column (`lookup`).
    Both(usize, String),
}

/// The rows a SQL join reads a side: one search page (the stock plugin's block size is 10,000).
const JOIN_BLOCK: usize = 9_999;

/// The two searches of a join and how their answers combine.
#[derive(Debug, Clone)]
pub struct JoinPlan {
    left: Plan,
    right_index: String,
    right_body: Value,
    out: Plan,
    picks: Vec<Pick>,
    /// Each key: the left column's position and the right field.
    keys: Vec<(usize, String)>,
    outer: bool,
    cap: usize,
    left_capped: bool,
    after: Option<(u64, u64)>,
    sort: Option<(usize, bool)>,
    /// How many leading columns the answer keeps; a column read only for the sort follows them.
    visible: usize,
}

/// Plans a `join` or `lookup`: the left search, the right search, and the output columns.
///
/// # Errors
///
/// A name in neither index, a name in both that the statement does not qualify, a statement
/// with no `fields` list, or anything the left search cannot push.
pub fn plan_join(
    sel: &Select,
    left: &Mapping,
    right: &Mapping,
    size_limit: usize,
) -> Result<JoinPlan, Error> {
    let join = sel
        .join
        .as_deref()
        .ok_or_else(|| Error::unsupported("a statement without a join"))?;
    let Some(want) = &join.out else {
        return Err(Error::unsupported(
            "a join needs a fields list naming the columns to keep",
        ));
    };
    let mut left_names: Vec<String> = Vec::new();
    let at = |names: &mut Vec<String>, n: &str| {
        names.iter().position(|x| x == n).unwrap_or_else(|| {
            names.push(n.to_owned());
            names.len().saturating_sub(1)
        })
    };
    let mut picks = Vec::new();
    let mut columns = Vec::new();
    for (side, name) in want {
        let (l, r) = (left.field(name), right.field(name));
        let (pick, ty) = match (side, l, r) {
            (Some(Side::Left), Some(f), _) | (None, Some(f), None) => {
                (Pick::Left(at(&mut left_names, name)), f.es_type.clone())
            }
            (Some(Side::Right), _, Some(f)) | (None, None, Some(f)) => {
                (Pick::Right(name.clone()), f.es_type.clone())
            }
            (None, Some(f), Some(_)) if join.lookup => (
                Pick::Both(at(&mut left_names, name), name.clone()),
                f.es_type.clone(),
            ),
            (None, Some(_), Some(_)) => {
                return Err(Error::unsupported(format!(
                    "the field [{name}] is in both indices; write it with its alias"
                )));
            }
            _ => {
                lookup(left, name).or_else(|_| lookup(right, name))?;
                return Err(Error::unsupported("a field of the wrong side"));
            }
        };
        picks.push(pick);
        let label = join.labels.as_ref().and_then(|l| l.get(columns.len()));
        columns.push(Column {
            name: label.unwrap_or(name).clone(),
            alias: None,
            ty: ppl_type(&ty),
            source: Source::Id,
        });
    }
    let mut keys = Vec::new();
    let mut right_fields: Vec<String> = Vec::new();
    for (l, r) in &join.on {
        lookup(left, l)?;
        lookup(right, r)?;
        keys.push((at(&mut left_names, l), r.clone()));
        right_fields.push(r.clone());
    }
    for p in &picks {
        if let Pick::Right(f) | Pick::Both(_, f) = p {
            right_fields.push(f.clone());
        }
    }
    let mut seen = Vec::new();
    right_fields.retain(|f| {
        let new = !seen.contains(f);
        seen.push(f.clone());
        new
    });
    let sql = join.labels.is_some();
    let block = if sql { JOIN_BLOCK } else { size_limit };
    let cap_rows = u64::try_from(size_limit).unwrap_or(u64::MAX);
    let after = match (join.after, sql) {
        (Some((from, n)), true) => Some((from, n.min(cap_rows))),
        (None, true) => Some((0, cap_rows)),
        (after, false) => after,
    };
    let mut one = sel.clone();
    one.join = None;
    one.items = left_names
        .iter()
        .map(|n| Item::Field(n.clone(), None))
        .collect();
    let left_capped = sel.limit.is_none();
    let planned = plan(&one, left, block.saturating_add(1))?;
    let right_body = match &join.right_filter {
        None => json!({
            "size": block.saturating_add(1),
            "_source": {"includes": right_fields},
            "sort": [{"_doc": {"order": "asc"}}],
        }),
        Some(filter) => {
            let mut side = one.clone();
            side.from = vec![join.index.clone()];
            side.filter = Some(filter.clone());
            side.items = right_fields
                .iter()
                .map(|n| Item::Field(n.clone(), None))
                .collect();
            let mut body = plan(&side, right, block.saturating_add(1))?.body().clone();
            body["sort"] = json!([{"_doc": {"order": "asc"}}]);
            body
        }
    };
    let visible = columns.len().saturating_sub(usize::from(join.hidden));
    let mut out = planned.clone();
    columns.truncate(visible);
    out.columns = columns;
    out.shape = Shape::Hits;
    Ok(JoinPlan {
        left: planned,
        right_index: join.index.clone(),
        right_body,
        out,
        picks,
        keys,
        outer: join.outer,
        cap: block,
        left_capped,
        after,
        sort: join.sort,
        visible,
    })
}

impl JoinPlan {
    /// The search body for the left index.
    #[must_use]
    pub fn left_body(&self) -> &Value {
        self.left.body()
    }

    /// The other index.
    #[must_use]
    pub fn right_index(&self) -> &str {
        &self.right_index
    }

    /// The search body for the other index.
    #[must_use]
    pub fn right_body(&self) -> &Value {
        &self.right_body
    }

    /// Whether the left search holds a `script` query.
    #[must_use]
    pub fn uses_script(&self) -> bool {
        self.left.uses_script()
    }

    /// The plan the answer is written with: the kept columns, in order.
    #[must_use]
    pub fn plan(&self) -> &Plan {
        &self.out
    }

    /// Joins the answer of the left search with the answer of the right one.
    ///
    /// # Errors
    ///
    /// Either side holding more rows than one page.
    pub fn rows(&self, left: &Value, right: &Value) -> Result<Vec<Vec<Value>>, Error> {
        let page = || {
            Error::unsupported(format!(
                "a join reads one page of rows a side (at most {}); narrow it with where or head",
                self.cap
            ))
        };
        let lrows = crate::rows(&self.left, left)?;
        if self.left_capped && lrows.len() > self.cap {
            return Err(page());
        }
        let docs = right
            .get("hits")
            .and_then(|h| h.get("hits"))
            .and_then(Value::as_array)
            .ok_or_else(|| Error::unsupported("the search answer has no hits"))?;
        if docs.len() > self.cap {
            return Err(page());
        }
        let mut table: HashMap<String, Vec<&Value>> = HashMap::new();
        for d in docs {
            let src = d.get("_source").unwrap_or(&Value::Null);
            let vals: Vec<&Value> = self.keys.iter().map(|(_, f)| dig(src, f)).collect();
            if let Some(k) = key(&vals) {
                table.entry(k).or_default().push(src);
            }
        }
        // The rows wanted: the `head`'s window, else at most one block, so a many-to-many join
        // never builds more than it keeps.
        let mut want = self.after.map_or(self.cap, |(from, n)| {
            usize::try_from(from)
                .unwrap_or(usize::MAX)
                .saturating_add(usize::try_from(n).unwrap_or(usize::MAX))
        });
        if self.sort.is_some() {
            // A sort needs every joined row, so one more than a block means it does not fit.
            want = self.cap.saturating_add(1);
        }
        let mut out = Vec::new();
        'rows: for row in &lrows {
            let vals: Vec<&Value> = self.keys.iter().map(|(i, _)| &row[*i]).collect();
            let hits = key(&vals).and_then(|k| table.get(&k));
            let matches: &[&Value] = hits.map_or(&[], Vec::as_slice);
            for m in matches {
                out.push(self.build(row, Some(m)));
                if out.len() >= want {
                    break 'rows;
                }
            }
            if matches.is_empty() && self.outer {
                out.push(self.build(row, None));
                if out.len() >= want {
                    break 'rows;
                }
            }
        }
        if let Some((at, desc)) = self.sort {
            if out.len() > self.cap {
                return Err(page());
            }
            out.sort_by(|a, b| {
                let o = by_value(&a[at], &b[at]);
                if desc { o.reverse() } else { o }
            });
        }
        if let Some((from, n)) = self.after {
            let from = usize::try_from(from).unwrap_or(usize::MAX);
            let n = usize::try_from(n).unwrap_or(usize::MAX);
            out = out.into_iter().skip(from).take(n).collect();
        }
        for row in &mut out {
            row.truncate(self.visible);
        }
        Ok(out)
    }

    fn build(&self, row: &[Value], doc: Option<&Value>) -> Vec<Value> {
        self.picks
            .iter()
            .map(|p| match (p, doc) {
                (Pick::Left(i) | Pick::Both(i, _), None) => row[*i].clone(),
                (Pick::Left(i), Some(_)) => row[*i].clone(),
                (Pick::Right(_), None) => Value::Null,
                (Pick::Right(f) | Pick::Both(_, f), Some(d)) => dig(d, f).clone(),
            })
            .collect()
    }
}

/// The value at a dotted `path` of a document, or null.
fn dig<'a>(doc: &'a Value, path: &str) -> &'a Value {
    if let Some(v) = doc.get(path) {
        return v;
    }
    path.split('.')
        .try_fold(doc, |d, part| d.get(part))
        .unwrap_or(&Value::Null)
}

/// The key of a row: its values joined, or `None` when any is null.
fn key(values: &[&Value]) -> Option<String> {
    if values.iter().any(|v| v.is_null()) {
        return None;
    }
    Some(
        values
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\u{1}"),
    )
}

/// Nulls first, then numbers by value and everything else by its text.
fn by_value(a: &Value, b: &Value) -> std::cmp::Ordering {
    match (a, b) {
        (Value::Null, Value::Null) => std::cmp::Ordering::Equal,
        (Value::Null, _) => std::cmp::Ordering::Less,
        (_, Value::Null) => std::cmp::Ordering::Greater,
        (Value::Number(x), Value::Number(y)) => x
            .as_f64()
            .partial_cmp(&y.as_f64())
            .unwrap_or(std::cmp::Ordering::Equal),
        (Value::String(x), Value::String(y)) => x.cmp(y),
        _ => a.to_string().cmp(&b.to_string()),
    }
}
