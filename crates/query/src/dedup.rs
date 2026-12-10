//! PPL `dedup <field>`: the first document of each distinct value of the field, as one
//! paged `composite` over the field with a one-hit `top_hits` under it.

use serde_json::{Map, Value, json};

use crate::ast::{Item, Select};
use crate::plan::{Column, Plan, Shape, Source, exact_name, lookup};
use crate::plan_query::query;
use crate::{Error, Field, Mapping};

/// The name of the `top_hits` aggregation.
pub(crate) const TOP: &str = "dedup";
/// Buckets asked for in one page of the composite.
const PAGE: usize = 1000;

pub(crate) fn plan(sel: &Select, mapping: &Mapping, size_limit: usize) -> Result<Plan, Error> {
    let [key] = sel.dedup.as_slice() else {
        return Err(Error::unsupported("dedup takes one field"));
    };
    if !sel.order.is_empty() {
        return Err(Error::unsupported("a sort with dedup is not supported yet"));
    }
    if sel.distinct || !sel.group.is_empty() || !sel.having.is_empty() || !sel.having_or.is_empty()
    {
        return Err(Error::unsupported("stats and dedup cannot be combined yet"));
    }
    let f = lookup(mapping, key)?;
    let name = exact_name(key, f, "group on")?;
    let mut columns = Vec::new();
    let mut column = |name: &str, alias: Option<String>, ty: &str| {
        let source = if name == key {
            Source::Group(name.to_owned())
        } else {
            Source::Top(name.to_owned())
        };
        columns.push(Column {
            name: name.to_owned(),
            alias,
            ty: ty.to_owned(),
            source,
        });
    };
    for item in &sel.items {
        match item {
            Item::Star => {
                for (n, leaf) in mapping.star_columns() {
                    column(&n, None, leaf.map_or("object", Field::sql_type));
                }
            }
            Item::StarExcept(skip) => {
                for (n, leaf) in mapping.star_columns() {
                    if leaf.is_some() && !skip.contains(&n) {
                        column(&n, None, leaf.map_or("object", Field::sql_type));
                    }
                }
            }
            Item::Field(n, alias) => {
                let f = lookup(mapping, n)?;
                column(n, alias.clone(), f.sql_type());
            }
            Item::Flatten(_) | Item::Window(_) => {
                unreachable!("expanded or refused before planning")
            }
            Item::Expr(..) | Item::Agg(..) => {
                return Err(Error::unsupported("only fields can follow a dedup for now"));
            }
        }
    }
    let includes: Vec<Value> = columns
        .iter()
        .filter(|c| matches!(c.source, Source::Top(_)))
        .map(|c| Value::String(c.name.clone()))
        .collect();
    let mut body = Map::new();
    body.insert("from".into(), json!(0));
    body.insert("size".into(), json!(0));
    if let Some(filter) = &sel.filter {
        body.insert("query".into(), query(filter, mapping)?);
    }
    let sources = json!([{key.clone(): {"terms": {
        "field": name, "missing_bucket": false, "order": "asc"}}}]);
    body.insert(
        "aggregations".into(),
        json!({crate::aggregate::COMPOSITE: {
            "composite": {"size": PAGE, "sources": sources},
            "aggregations": {TOP: {"top_hits": {
                "size": 1,
                "_source": {"includes": includes, "excludes": []}}}}}}),
    );
    Ok(Plan {
        body: Value::Object(body),
        columns,
        shape: Shape::Aggs {
            grouped: true,
            having: Vec::new(),
            sort: Vec::new(),
            offset: usize::try_from(sel.offset).unwrap_or(usize::MAX),
            limit: sel
                .limit
                .map_or(size_limit, |n| usize::try_from(n).unwrap_or(usize::MAX)),
        },
        ppl: false,
        reversed: false,
    })
}
