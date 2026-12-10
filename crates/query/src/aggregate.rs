//! Aggregates and `GROUP BY`: lowering to `aggregations` with one paged `composite`, and
//! the rows the buckets give.

use serde_json::{Map, Value, json};

use crate::ast::{Agg, CmpOp, Dialect, Item, Lit, Select};
use crate::mapping::Field;
use crate::plan::{Column, Plan, Shape, Source, exact_name, lookup};
use crate::plan_query::query;
use crate::{Error, Mapping};

/// The name of the composite aggregation, as the plugin names it.
pub(crate) const COMPOSITE: &str = "composite_buckets";
/// Buckets asked for in one page of the composite.
const PAGE: usize = 1000;

fn numeric(f: &Field) -> bool {
    matches!(
        f.es_type.as_str(),
        "byte" | "short" | "integer" | "long" | "float" | "half_float" | "double" | "scaled_float"
    )
}

/// The aggregation body and result type of one aggregate.
fn lower(agg: &Agg, mapping: &Mapping) -> Result<(Value, String), Error> {
    let Some(field) = &agg.field else {
        return Ok((
            json!({"value_count": {"field": "_index"}}),
            "long".to_owned(),
        ));
    };
    let f = lookup(mapping, field)?;
    if agg.distinct {
        let name = exact_name(field, f, "count the distinct values of")?;
        return Ok((json!({"cardinality": {"field": name}}), "long".to_owned()));
    }
    if agg.func == "count" {
        return Ok((json!({"value_count": {"field": field}}), "long".to_owned()));
    }
    if !numeric(f) {
        return Err(Error::semantic(format!(
            "{} function expected a number, but the field [{field}] is {}",
            agg.func,
            f.sql_type()
        )));
    }
    if let Some(p) = percent_of(&agg.name()) {
        return Ok((
            json!({"percentiles": {"field": field, "percents": [p], "keyed": true}}),
            f.sql_type().to_owned(),
        ));
    }
    if stat_key(&agg.func) != "value" {
        return Ok((
            json!({"extended_stats": {"field": field, "sigma": 2.0}}),
            "double".to_owned(),
        ));
    }
    let ty = if agg.func == "avg" {
        "double"
    } else {
        f.sql_type()
    };
    Ok((json!({agg.func.clone(): {"field": field}}), ty.to_owned()))
}

/// The percent of a percentile column named `percentile(age,90)`.
fn percent_of(name: &str) -> Option<f64> {
    let (func, rest) = name.split_once('(')?;
    if !crate::parser_agg::PPL_PERCENTILE.contains(&func) {
        return None;
    }
    rest.strip_suffix(')')?
        .rsplit_once(',')?
        .1
        .trim()
        .parse()
        .ok()
}

/// The value of the one percent an aggregation answered, whatever way the engine spells its key.
fn percentile_value(x: &Value, p: f64) -> Option<&Value> {
    x.get("values")?
        .as_object()?
        .iter()
        .find(|(k, _)| k.parse::<f64>().is_ok_and(|k| k == p))
        .map(|(_, v)| v)
}

/// Where an aggregate's answer is in its aggregation: `value`, or the member of an
/// `extended_stats` that the variance or deviation function reads.
fn stat_key(func: &str) -> &'static str {
    match func {
        "var_samp" => "variance_sampling",
        "var_pop" | "variance" => "variance_population",
        "stddev_samp" => "std_deviation_sampling",
        "stddev_pop" | "stddev" => "std_deviation_population",
        _ => "value",
    }
}

pub(crate) fn plan(sel: &Select, mapping: &Mapping, size_limit: usize) -> Result<Plan, Error> {
    let mut group: Vec<String> = sel.group.clone();
    let mut columns = Vec::new();
    let mut aggs = Map::new();
    let mut distinct_seen = false;
    for item in &sel.items {
        match item {
            Item::Flatten(_) | Item::Window(_) => {
                unreachable!("expanded or refused before planning")
            }
            Item::Expr(..) => {
                return Err(Error::unsupported(
                    "a function cannot be combined with aggregates or GROUP BY yet",
                ));
            }
            Item::Star | Item::StarExcept(_) => {
                return Err(Error::unsupported(
                    "* cannot be combined with aggregates or GROUP BY",
                ));
            }
            Item::Field(name, alias) => {
                if sel.distinct && !group.contains(name) {
                    group.push(name.clone());
                }
                if !group.contains(name) {
                    return Err(Error::semantic(format!(
                        "the field [{name}] must be in GROUP BY or inside an aggregate"
                    )));
                }
                let f = lookup(mapping, crate::span::parse(name).map_or(name, |(f, _)| f))?;
                columns.push(Column {
                    name: name.clone(),
                    alias: alias.clone(),
                    ty: f.sql_type().to_owned(),
                    source: Source::Group(name.clone()),
                });
            }
            Item::Agg(agg, alias) => {
                if agg.distinct && sel.dialect == Dialect::Sql && distinct_seen {
                    return Err(Error::unsupported(
                        "more than one COUNT(DISTINCT ...) in a statement is answered by the plugin's legacy engine, which is not ported",
                    ));
                }
                distinct_seen |= agg.distinct;
                let (body, ty) = lower(agg, mapping)?;
                let name = agg.name();
                aggs.insert(name.clone(), body);
                columns.push(Column {
                    name: name.clone(),
                    alias: alias.clone(),
                    ty,
                    source: Source::Agg(name),
                });
            }
        }
    }
    let mut body = Map::new();
    body.insert("from".into(), json!(0));
    body.insert("size".into(), json!(0));
    if let Some(filter) = &sel.filter {
        body.insert("query".into(), query(filter, mapping)?);
    }
    if group.is_empty() {
        if !sel.order.is_empty() {
            return Err(Error::unsupported(
                "ORDER BY needs GROUP BY next to aggregates",
            ));
        }
        body.insert("aggregations".into(), Value::Object(aggs));
    } else {
        let mut sources = Vec::new();
        for g in &group {
            let span = crate::span::parse(g);
            let field = span.map_or(g.as_str(), |(f, _)| f);
            let f = lookup(mapping, field)?;
            let name = exact_name(field, f, "group on")?;
            let desc = sel
                .order
                .iter()
                .find(|o| &o.field == g)
                .is_some_and(|o| o.desc);
            let order = if desc { "desc" } else { "asc" };
            if let Some((_, width)) = span {
                let date = f.sql_type() == "timestamp";
                let number = matches!(
                    f.es_type.as_str(),
                    "byte"
                        | "short"
                        | "integer"
                        | "long"
                        | "float"
                        | "double"
                        | "half_float"
                        | "scaled_float"
                );
                let kind = match width {
                    crate::span::Width::Number(_) if number => "histogram",
                    crate::span::Width::Fixed(..) | crate::span::Width::Calendar(_) if date => {
                        "date_histogram"
                    }
                    _ => {
                        return Err(Error::unsupported(
                            "span takes a width on a number and a time unit on a date",
                        ));
                    }
                };
                let mut src = json!({"field": name, "missing_bucket": true,
                    "missing_order": "first", "order": order});
                match width {
                    crate::span::Width::Number(n) => src["interval"] = json!(n),
                    crate::span::Width::Fixed(..) => {
                        src["fixed_interval"] = json!(width.interval())
                    }
                    crate::span::Width::Calendar(_) => {
                        src["calendar_interval"] = json!(width.interval());
                    }
                }
                sources.push(json!({g.clone(): {kind: src}}));
                continue;
            }
            sources.push(json!({g.clone(): {"terms": {
                "field": name, "missing_bucket": true, "missing_order": "first",
                "order": order}}}));
        }
        let mut comp = json!({"composite": {"size": PAGE, "sources": sources}});
        if !aggs.is_empty() {
            comp["aggregations"] = Value::Object(aggs);
        }
        body.insert("aggregations".into(), json!({COMPOSITE: comp}));
    }
    let mut sort = Vec::new();
    for o in sel.order.iter().filter(|o| !group.contains(&o.field)) {
        let Some(i) = columns
            .iter()
            .position(|c| c.name == o.field || c.alias.as_deref() == Some(&o.field))
        else {
            return Err(Error::semantic(format!(
                "ORDER BY [{}] must be a GROUP BY field or a column of the select list",
                o.field
            )));
        };
        sort.push((i, o.desc));
    }
    let mut having = Vec::new();
    for h in &sel.having {
        let hit = columns.iter().position(|c| {
            matches!(c.source, Source::Agg(_))
                && (c.name == h.target || c.alias.as_deref() == Some(&h.target))
        });
        let Some(c) = hit else {
            return Err(Error::semantic(format!(
                "HAVING [{}] must name an aggregate of the select list",
                h.target
            )));
        };
        having.push(vec![(c, h.op, h.lit.clone())]);
    }
    if !sel.having_or.is_empty() {
        let mut any = Vec::new();
        for h in &sel.having_or {
            let hit = columns.iter().position(|c| {
                matches!(c.source, Source::Agg(_) | Source::Group(_))
                    && (c.name == h.target || c.alias.as_deref() == Some(&h.target))
            });
            let Some(c) = hit else {
                return Err(Error::semantic(format!(
                    "[{}] must name an aggregate or a group field of the select list",
                    h.target
                )));
            };
            any.push((c, h.op, h.lit.clone()));
        }
        having.push(any);
    }
    Ok(Plan {
        body: Value::Object(body),
        columns,
        shape: Shape::Aggs {
            grouped: !group.is_empty(),
            having,
            sort,
            offset: usize::try_from(sel.offset).unwrap_or(usize::MAX),
            limit: sel
                .limit
                .map_or(size_limit, |n| usize::try_from(n).unwrap_or(usize::MAX)),
        },
        ppl: false,
        reversed: false,
    })
}

/// A number the way the column's type prints it: whole numbers as integers.
fn typed(ty: &str, v: Option<&Value>) -> Value {
    let Some(Value::Number(n)) = v else {
        return Value::Null;
    };
    match n.as_f64() {
        #[allow(clippy::cast_possible_truncation)]
        Some(f)
            if matches!(
                ty,
                "long" | "integer" | "short" | "byte" | "bigint" | "int" | "smallint" | "tinyint"
            ) =>
        {
            json!(f as i64)
        }
        _ => Value::Number(n.clone()),
    }
}

fn passes(v: &Value, op: CmpOp, lit: &Lit) -> bool {
    if let (Value::String(a), Lit::Str(b)) = (v, lit) {
        return match op {
            CmpOp::Eq => a == b,
            CmpOp::Ne => a != b,
            CmpOp::Lt => a < b,
            CmpOp::Le => a <= b,
            CmpOp::Gt => a > b,
            CmpOp::Ge => a >= b,
        };
    }
    let (Some(a), Lit::Int(_) | Lit::Float(_)) = (v.as_f64(), lit) else {
        return false;
    };
    let b = match lit {
        #[allow(clippy::cast_precision_loss)]
        Lit::Int(n) => *n as f64,
        Lit::Float(f) => *f,
        _ => return false,
    };
    match op {
        CmpOp::Eq => a == b,
        CmpOp::Ne => a != b,
        CmpOp::Lt => a < b,
        CmpOp::Le => a <= b,
        CmpOp::Gt => a > b,
        CmpOp::Ge => a >= b,
    }
}

pub(crate) fn rows(plan: &Plan, response: &Value) -> Result<Vec<Vec<Value>>, Error> {
    let Shape::Aggs {
        grouped, having, ..
    } = &plan.shape
    else {
        return Ok(Vec::new());
    };
    let aggs = response
        .get("aggregations")
        .ok_or_else(|| Error::unsupported("the search answer has no aggregations"))?;
    let empty = Vec::new();
    let buckets: Vec<&Value> = if *grouped {
        aggs.get(COMPOSITE)
            .and_then(|c| c.get("buckets"))
            .and_then(Value::as_array)
            .unwrap_or(&empty)
            .iter()
            .collect()
    } else {
        vec![aggs]
    };
    // ALLOC: one row a bucket; a page holds at most `PAGE` buckets.
    let mut out = Vec::with_capacity(buckets.len());
    for b in buckets {
        let row: Vec<Value> = plan
            .columns
            .iter()
            .map(|c| match &c.source {
                Source::Group(g) => {
                    let key = b.get("key").and_then(|k| k.get(g));
                    if matches!(
                        crate::span::parse(g),
                        Some((
                            _,
                            crate::span::Width::Fixed(..) | crate::span::Width::Calendar(_)
                        ))
                    ) {
                        key.and_then(Value::as_i64)
                            .and_then(crate::span::timestamp)
                            .map_or(Value::Null, Value::String)
                    } else if crate::span::parse(g).is_some() {
                        // The type may already carry the plugin's name for it.
                        let whole = matches!(
                            c.ty.as_str(),
                            "long"
                                | "integer"
                                | "short"
                                | "byte"
                                | "bigint"
                                | "int"
                                | "smallint"
                                | "tinyint"
                        );
                        typed(if whole { "long" } else { &c.ty }, key)
                    } else {
                        key.cloned().unwrap_or(Value::Null)
                    }
                }
                Source::Agg(a) => match percent_of(a) {
                    // A group with no value answers 0, as the plugin does.
                    Some(p) => match typed(&c.ty, b.get(a).and_then(|x| percentile_value(x, p))) {
                        Value::Null if c.ty == "double" => json!(0.0),
                        Value::Null => json!(0),
                        v => v,
                    },
                    None => typed(&c.ty, b.get(a).and_then(|x| x.get(stat_key(func_of(a))))),
                },
                Source::Top(f) => b
                    .get(crate::dedup::TOP)
                    .and_then(|t| t.get("hits"))
                    .and_then(|h| h.get("hits"))
                    .and_then(|h| h.get(0))
                    .and_then(|h| h.get("_source"))
                    .and_then(|s| crate::result::dig(s, f))
                    .cloned()
                    .unwrap_or(Value::Null),
                _ => Value::Null,
            })
            .collect();
        if having.iter().any(|any| {
            !any.iter()
                .any(|(at, op, lit)| row.get(*at).is_some_and(|v| passes(v, *op, lit)))
        }) {
            continue;
        }
        out.push(row);
    }
    Ok(out)
}

/// The function of an aggregate's column name: `var_samp` of `var_samp(age)`.
fn func_of(name: &str) -> &str {
    name.split('(').next().unwrap_or(name)
}

fn compare(a: &Value, b: &Value) -> std::cmp::Ordering {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => x.total_cmp(&y),
        _ => match (a, b) {
            (Value::Null, Value::Null) => std::cmp::Ordering::Equal,
            (Value::Null, _) => std::cmp::Ordering::Less,
            (_, Value::Null) => std::cmp::Ordering::Greater,
            _ => plain_text(a).cmp(&plain_text(b)),
        },
    }
}

fn plain_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Order by the non-key columns, then drop `offset` rows and keep at most `limit`.
pub(crate) fn finish(shape: &Shape, mut rows: Vec<Vec<Value>>) -> Vec<Vec<Value>> {
    let Shape::Aggs {
        sort,
        offset,
        limit,
        ..
    } = shape
    else {
        return rows;
    };
    if !sort.is_empty() {
        rows.sort_by(|a, b| {
            for (i, desc) in sort {
                let o = compare(
                    a.get(*i).unwrap_or(&Value::Null),
                    b.get(*i).unwrap_or(&Value::Null),
                );
                let o = if *desc { o.reverse() } else { o };
                if o.is_ne() {
                    return o;
                }
            }
            std::cmp::Ordering::Equal
        });
    }
    rows.into_iter().skip(*offset).take(*limit).collect()
}
