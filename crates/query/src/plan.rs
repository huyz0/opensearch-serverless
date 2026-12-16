//! Lowers a `SELECT` to a search body and the columns it answers.

use serde_json::{Map, Value, json};

use crate::ast::{Dialect, Item, Select};
use crate::plan_query::query;
use crate::{Error, Field, Mapping};

/// Where a column's value comes from in a hit.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Source {
    Field(String),
    /// A scalar expression, evaluated over each hit's `_source`.
    Expr(crate::expr::Expr),
    Id,
    Index,
    /// Window `i` of the plan's window spec.
    Window(usize),
    Score,
    /// A `GROUP BY` key of a bucket.
    Group(String),
    /// An aggregate of a bucket or of the whole result.
    Agg(String),
    /// A field of the first document of a bucket (`dedup`'s `top_hits`).
    Top(String),
}

/// What a plan's answer looks like.
#[derive(Debug, Clone)]
pub(crate) enum Shape {
    /// One row a hit.
    Hits,
    /// Rows a window command computes in memory over one page of hits.
    Window(crate::window::Spec),
    /// One row of constants: a `SELECT` with no `FROM`, answered without a search.
    Const,
    /// Rows from aggregations: whether a composite pages them, and the `HAVING` to apply: a row stays when every group has a term that holds.
    Aggs {
        grouped: bool,
        having: Vec<Vec<(usize, crate::ast::CmpOp, crate::ast::Lit)>>,
        /// Columns to order the bucket rows by when the order is not on group keys.
        sort: Vec<(usize, bool)>,
        offset: usize,
        /// The most rows kept after ordering.
        limit: usize,
    },
}

/// One output column.
#[derive(Debug, Clone)]
pub struct Column {
    pub(crate) name: String,
    pub(crate) alias: Option<String>,
    pub(crate) ty: String,
    pub(crate) source: Source,
}

impl Column {
    /// The field or metadata name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The name the statement gave it with `AS`.
    #[must_use]
    pub fn alias(&self) -> Option<&str> {
        self.alias.as_deref()
    }

    /// The type name the plugin reports.
    #[must_use]
    pub fn sql_type(&self) -> &str {
        &self.ty
    }
}

/// A search body and the columns it answers.
#[derive(Debug, Clone)]
pub struct Plan {
    pub(crate) body: Value,
    pub(crate) columns: Vec<Column>,
    pub(crate) shape: Shape,
    pub(crate) ppl: bool,
    /// The rows of one page come back last first (a PPL `reverse` after a `head`).
    pub(crate) reversed: bool,
}

impl Plan {
    /// The search body.
    #[must_use]
    pub fn body(&self) -> &Value {
        &self.body
    }

    /// Whether the search body holds a `script` query, which a node serves only with its
    /// Painless compiler on.
    #[must_use]
    pub fn uses_script(&self) -> bool {
        self.body.get("query").is_some_and(has_script)
    }

    /// Whether the answer is one page of a composite aggregation, so the caller asks for the
    /// next page while [`Plan::next_page`] gives one.
    #[must_use]
    pub fn is_paged(&self) -> bool {
        matches!(self.shape, Shape::Aggs { grouped: true, .. })
    }

    /// The body that asks for the page after the one `response` answers, or `None` when it
    /// was the last.
    #[must_use]
    pub fn next_page(&self, response: &Value) -> Option<Value> {
        if !self.is_paged() {
            return None;
        }
        let after = response
            .get("aggregations")?
            .get(crate::aggregate::COMPOSITE)?
            .get("after_key")?;
        let mut body = self.body.clone();
        body.get_mut("aggregations")?
            .get_mut(crate::aggregate::COMPOSITE)?
            .get_mut("composite")?
            .as_object_mut()?
            .insert("after".into(), after.clone());
        Some(body)
    }

    /// How many buckets `response` holds (one for an ungrouped aggregate, none for hits).
    #[must_use]
    pub fn buckets(&self, response: &Value) -> usize {
        match self.shape {
            Shape::Aggs { grouped: true, .. } => response
                .get("aggregations")
                .and_then(|a| a.get(crate::aggregate::COMPOSITE))
                .and_then(|c| c.get("buckets"))
                .and_then(Value::as_array)
                .map_or(0, Vec::len),
            _ => 0,
        }
    }

    /// The rows ordered, offset and cut as the statement says: the part of an aggregate
    /// statement that needs every page first.
    #[must_use]
    pub fn finish(&self, rows: Vec<Vec<Value>>) -> Vec<Vec<Value>> {
        crate::aggregate::finish(&self.shape, rows)
    }

    /// The columns, in select order.
    #[must_use]
    pub fn columns(&self) -> &[Column] {
        &self.columns
    }
}

fn meta(name: &str) -> Option<(Source, &'static str)> {
    match name {
        "_id" => Some((Source::Id, "keyword")),
        "_index" => Some((Source::Index, "keyword")),
        "_score" => Some((Source::Score, "float")),
        _ => None,
    }
}

pub(crate) fn lookup<'a>(mapping: &'a Mapping, name: &str) -> Result<&'a Field, Error> {
    mapping.field(name).ok_or_else(|| {
        // ALLOC: one message, bounded by the identifier limit.
        Error::semantic(format!(
            "can't resolve Symbol(namespace=FIELD_NAME, name={name}) in type env"
        ))
    })
}

/// Lowers `sel` over `mapping`; a result never has more than `size_limit` rows.
///
/// # Errors
///
/// A field the mapping lacks, or a construct with no search-body form.
pub fn plan(sel: &Select, mapping: &Mapping, size_limit: usize) -> Result<Plan, Error> {
    if sel.join.is_some() {
        return Err(Error::unsupported("a join is planned with plan_join"));
    }
    match sel.dialect {
        Dialect::Sql => plan_sql(sel, mapping, size_limit),
        Dialect::Ppl => plan_sql(sel, mapping, size_limit)
            .and_then(|p| {
                if sel.reverse_page && !matches!(p.shape, Shape::Hits) {
                    return Err(Error::unsupported(
                        "reverse after a sort and a head is not supported beside stats, dedup or a window",
                    ));
                }
                Ok(p)
            })
            .map(ppl_names)
            .map_err(Error::into_ppl),
    }
}

/// PPL's names for what the planner lowered: an alias is the column's name, `count(*)` is
/// `count()`, and the types are PPL's.
fn ppl_names(mut p: Plan) -> Plan {
    for c in &mut p.columns {
        c.name = match c.alias.take() {
            Some(a) => a,
            None if c.name == "count(*)" => "count()".to_owned(),
            None => c.name.clone(),
        };
        c.ty = ppl_type(&c.ty);
    }
    p.ppl = true;
    p
}

/// PPL's name for a mapping type.
pub(crate) fn ppl_type(ty: &str) -> String {
    match ty {
        "keyword" | "text" => "string",
        "integer" => "int",
        "long" => "bigint",
        "short" => "smallint",
        "byte" => "tinyint",
        "object" | "nested" => "struct",
        other => other,
    }
    .to_owned()
}

/// `SELECT <constants>` with no `FROM`: one row, no search.
fn plan_const(sel: &Select) -> Result<Plan, Error> {
    let mut columns = Vec::new();
    for item in &sel.items {
        let Item::Expr(expr, alias, text) = item else {
            return Err(Error::unsupported(
                "a SELECT with no FROM takes expressions only",
            ));
        };
        columns.push(Column {
            name: text.clone(),
            alias: alias.clone(),
            ty: expr.sql_type(&Mapping::default()),
            source: Source::Expr(expr.clone()),
        });
    }
    Ok(Plan {
        body: json!({}),
        columns,
        shape: Shape::Const,
        ppl: false,
        reversed: false,
    })
}

fn plan_sql(sel: &Select, mapping: &Mapping, size_limit: usize) -> Result<Plan, Error> {
    let expanded;
    let sel = if sel.flatten.is_empty() {
        sel
    } else {
        expanded = crate::flatten::expand(sel, mapping)?;
        &expanded
    };
    if sel.from.is_empty() {
        return plan_const(sel);
    }
    let aggregates = !sel.dedup.is_empty() || sel.items.iter().any(|i| matches!(i, Item::Agg(..)));
    if aggregates && !sel.fills.is_empty() {
        return Err(Error::unsupported(
            "fillnull before stats or dedup is not supported yet",
        ));
    }
    if !sel.dedup.is_empty() {
        return crate::dedup::plan(sel, mapping, size_limit);
    }
    if sel.distinct || !sel.group.is_empty() || sel.items.iter().any(|i| matches!(i, Item::Agg(..)))
    {
        return crate::aggregate::plan(sel, mapping, size_limit);
    }
    let mut columns = Vec::new();
    let mut includes: Vec<Value> = Vec::new();
    let mut score = false;
    for item in &sel.items {
        match item {
            Item::Star => {
                for (name, leaf) in mapping.star_columns() {
                    includes.push(Value::String(name.clone()));
                    columns.push(Column {
                        name: name.clone(),
                        alias: None,
                        ty: leaf.map_or("object", Field::sql_type).to_owned(),
                        source: Source::Field(name),
                    });
                }
            }
            Item::StarExcept(skip) => {
                for (name, leaf) in mapping.star_columns() {
                    if leaf.is_some() {
                        if !skip.contains(&name) {
                            includes.push(Value::String(name.clone()));
                            columns.push(Column {
                                name: name.clone(),
                                alias: None,
                                ty: leaf.map_or("object", Field::sql_type).to_owned(),
                                source: Source::Field(name),
                            });
                        }
                        continue;
                    }
                    // An object: its own column, then each leaf under it.
                    if !skip.contains(&name) {
                        columns.push(Column {
                            name: name.clone(),
                            alias: None,
                            ty: "object".to_owned(),
                            source: Source::Field(name.clone()),
                        });
                    }
                    let under = format!("{name}.");
                    for (path, f) in mapping.fields().filter(|(p, _)| p.starts_with(&under)) {
                        if !skip.iter().any(|s| s == path) {
                            includes.push(Value::String(path.to_owned()));
                            columns.push(Column {
                                name: path.to_owned(),
                                alias: None,
                                ty: f.sql_type().to_owned(),
                                source: Source::Field(path.to_owned()),
                            });
                        }
                    }
                }
            }
            Item::Agg(..) => unreachable!("aggregates take the aggregate path"),
            Item::Flatten(_) => unreachable!("flatten is expanded before planning"),
            Item::Window(i) => {
                let w = sel
                    .windows
                    .get(*i)
                    .ok_or_else(|| Error::unsupported("a window"))?;
                columns.push(Column {
                    name: w.alias.clone(),
                    alias: None,
                    ty: crate::window::column_type(w, mapping)?,
                    source: Source::Window(*i),
                });
            }
            Item::Expr(expr, alias, text) => {
                crate::ppl_bin::check(expr, mapping)?;
                let mut read = Vec::new();
                expr.fields(&mut read);
                for f in read {
                    lookup(mapping, &f)?;
                    let f = Value::String(f);
                    if !includes.contains(&f) {
                        includes.push(f);
                    }
                }
                columns.push(Column {
                    name: text.clone(),
                    alias: alias.clone(),
                    ty: expr_type(sel, expr, mapping),
                    source: Source::Expr(expr.clone()),
                });
            }
            Item::Field(name, alias) => {
                if let Some((source, ty)) = meta(name) {
                    score |= source == Source::Score;
                    columns.push(Column {
                        name: name.clone(),
                        alias: alias.clone(),
                        ty: ty.to_owned(),
                        source,
                    });
                } else if sel.dialect == Dialect::Ppl && mapping.is_object(name) {
                    includes.push(Value::String(name.clone()));
                    columns.push(Column {
                        name: name.clone(),
                        alias: alias.clone(),
                        ty: "object".to_owned(),
                        source: Source::Field(name.clone()),
                    });
                } else {
                    let f = lookup(mapping, name)?;
                    includes.push(Value::String(name.clone()));
                    columns.push(Column {
                        name: name.clone(),
                        alias: alias.clone(),
                        ty: f.sql_type().to_owned(),
                        source: Source::Field(name.clone()),
                    });
                }
            }
        }
    }
    crate::fill::apply(&sel.fills, &mut columns, mapping)?;
    let windowed = crate::window::spec(sel, mapping, size_limit, &mut includes)?;
    let star_only = sel.items.iter().all(|i| matches!(i, Item::Star));
    let mut body = Map::new();
    let mut size = sel.limit.map_or(size_limit, |l| {
        usize::try_from(l).unwrap_or(usize::MAX).min(size_limit)
    });
    if windowed.as_ref().is_some_and(|s| s.cap.is_some()) {
        // One more than the cap tells a result that does not fit from one that does.
        size = size_limit.saturating_add(1);
    }
    body.insert("from".into(), json!(sel.offset));
    body.insert("size".into(), json!(size));
    if let Some(filter) = &sel.filter {
        body.insert("query".into(), query(filter, mapping)?);
    }
    if !star_only {
        if includes.is_empty() {
            body.insert("_source".into(), Value::Bool(false));
        } else {
            body.insert(
                "_source".into(),
                json!({"includes": includes, "excludes": []}),
            );
        }
    }
    let mut sort = Vec::new();
    for o in &sel.order {
        if o.field == "_score" {
            score = true;
            sort.push(json!({"_score": {"order": order(o.desc)}}));
            continue;
        }
        let f = lookup(mapping, &o.field)?;
        let key = exact_name(&o.field, f, "sort on")?;
        sort.push(json!({key: {"order": order(o.desc), "missing": if o.nulls_first.unwrap_or(!o.desc) { "_first" } else { "_last" }}}));
    }
    if score {
        body.insert("track_scores".into(), Value::Bool(true));
    }
    if sort.is_empty() {
        sort = crate::window::sort_keys(sel, mapping)?;
    }
    if sort.is_empty() && windowed.is_some() {
        // The rows a window sees are in index order unless a sort says otherwise.
        sort.push(json!({"_doc": {"order": "asc"}}));
    }
    if !sort.is_empty() {
        body.insert("sort".into(), Value::Array(sort));
    }
    Ok(Plan {
        body: Value::Object(body),
        columns,
        shape: windowed.map_or(Shape::Hits, Shape::Window),
        ppl: false,
        reversed: sel.reverse_page,
    })
}

fn order(desc: bool) -> &'static str {
    if desc { "desc" } else { "asc" }
}

/// The name a term, range, wildcard or sort runs on: a text field's keyword form.
pub(crate) fn exact_name(name: &str, f: &Field, what: &str) -> Result<String, Error> {
    if f.es_type == "text" {
        if f.keyword_sub {
            // ALLOC: one name, bounded by the identifier limit.
            return Ok(format!("{name}.keyword"));
        }
        if !matches!(what, "sort on" | "group on") {
            // The plugin runs the term on the analysed field itself.
            return Ok(name.to_owned());
        }
        return Err(Error::unsupported(format!(
            "cannot {what} the text field [{name}]: it has no keyword sub-field"
        )));
    }
    if matches!(f.es_type.as_str(), "object" | "nested") {
        return Err(Error::unsupported(format!(
            "cannot {what} the object field [{name}]"
        )));
    }
    Ok(name.to_owned())
}

fn has_script(v: &Value) -> bool {
    match v {
        Value::Object(m) => {
            m.get("script").is_some_and(|s| s.get("script").is_some()) || m.values().any(has_script)
        }
        Value::Array(a) => a.iter().any(has_script),
        _ => false,
    }
}

/// The type an expression column reports: PPL's arithmetic is `long` wide.
fn expr_type(sel: &Select, expr: &crate::expr::Expr, mapping: &Mapping) -> String {
    let ty = expr.sql_type(mapping);
    if sel.dialect == Dialect::Ppl && matches!(expr, crate::expr::Expr::Bin(..)) && ty == "integer"
    {
        return "long".to_owned();
    }
    ty
}
