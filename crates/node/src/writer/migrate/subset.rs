//! The subset a migration moves: a query of a restricted shape, decided
//! both by the search that copies a commit and, one document at a time, by
//! the replay of the tail (ADR 0220 item 5).
//!
//! Only `term`, `terms`, `range`, `exists` and `bool` are taken, over
//! keyword, numeric, date and boolean fields, and never `now`: for those a
//! document's `_source` alone says whether it matches, the same way the
//! index does, so the copy and the replay agree. Anything else is refused
//! when the migration starts.

use oss_doc::mapping::json::Json;
use oss_doc::mapping::{Formats, NumType};

/// The most clauses a subset query may hold, nested ones counted.
pub const MAX_CLAUSES: usize = 1_024;

/// How a field's values compare, from the target's mapping.
#[derive(Clone, Debug)]
pub enum Kind {
    /// `keyword` with no normalizer: the exact string.
    Keyword,
    /// An integral number type: values are truncated toward zero, as the
    /// index coerces them.
    Integral,
    /// A floating number type.
    Floating,
    /// `date`, in its mapping's formats.
    Date(Formats),
    /// `boolean`.
    Boolean,
}

impl Kind {
    /// The kind of a mapped number type.
    pub fn of_number(t: NumType) -> Self {
        match t {
            NumType::Byte | NumType::Short | NumType::Integer | NumType::Long => Kind::Integral,
            _ => Kind::Floating,
        }
    }
}

/// One clause of a subset query.
#[derive(Clone, Debug, PartialEq)]
pub enum Subset {
    /// `term`: the field holds the value.
    Term {
        /// The field's path.
        field: String,
        /// The value it must hold.
        value: Json,
    },
    /// `terms`: the field holds one of the values.
    Terms {
        /// The field's path.
        field: String,
        /// The values, any of which it may hold.
        values: Vec<Json>,
    },
    /// `range`: the field holds a value within the bounds.
    Range {
        /// The field's path.
        field: String,
        /// Exclusive lower bound.
        gt: Option<Json>,
        /// Inclusive lower bound.
        gte: Option<Json>,
        /// Exclusive upper bound.
        lt: Option<Json>,
        /// Inclusive upper bound.
        lte: Option<Json>,
    },
    /// `exists`: the field holds a value.
    Exists {
        /// The field's path.
        field: String,
    },
    /// `bool`: `must` and `filter` all, `must_not` none, and `should` at
    /// least `minimum_should_match` (1 when alone, else 0, as the index).
    Bool {
        /// `must` and `filter`.
        all: Vec<Subset>,
        /// `must_not`.
        none: Vec<Subset>,
        /// `should`.
        any: Vec<Subset>,
        /// How many of `any` must match.
        min_any: usize,
    },
}

fn bad(what: &str) -> String {
    // ALLOC: error path; one message.
    format!("a migration query {what}")
}

fn one_member(v: &Json) -> Result<(&str, &Json), String> {
    match v {
        Json::Obj(m) if m.len() == 1 => Ok((m[0].0.as_str(), &m[0].1)),
        _ => Err(bad("clause must be an object with one member")),
    }
}

fn scalar(v: &Json) -> Result<Json, String> {
    match v {
        Json::Str(s) if is_date_math(s) => Err(bad("may not use [now] or date math")),
        Json::Str(_) | Json::Num(_) | Json::Bool(_) => Ok(v.clone()),
        _ => Err(bad("value must be a string, number or boolean")),
    }
}

/// Whether `s` is date math: `now`, `now` and a rounding or an offset, or
/// an anchor with `||`.
fn is_date_math(s: &str) -> bool {
    let math = |rest: &str| rest.is_empty() || rest.starts_with(['+', '-', '/']);
    let s = s.trim();
    s.strip_prefix("now").is_some_and(math)
        || s.split_once("||").is_some_and(|(_, rest)| math(rest))
}

impl Subset {
    /// The clause `v` is, or why it is refused.
    ///
    /// # Errors
    ///
    /// A query kind or option outside the shape the module names, `now`,
    /// or more than [`MAX_CLAUSES`] clauses.
    pub fn parse(v: &Json) -> Result<Self, String> {
        let mut budget = MAX_CLAUSES;
        Self::parse_in(v, &mut budget)
    }

    fn parse_in(v: &Json, budget: &mut usize) -> Result<Self, String> {
        *budget = budget
            .checked_sub(1)
            .ok_or_else(|| bad("has too many clauses"))?;
        let (kind, body) = one_member(v)?;
        match kind {
            "term" => {
                let (field, value) = one_member(body)?;
                let value = match value {
                    Json::Obj(m) => match m.as_slice() {
                        [(k, v)] if k == "value" => v,
                        _ => return Err(bad("term takes only [value]")),
                    },
                    other => other,
                };
                Ok(Subset::Term {
                    field: field.to_owned(), // ALLOC: one field name.
                    value: scalar(value)?,
                })
            }
            "terms" => {
                let (field, values) = one_member(body)?;
                let Json::Arr(values) = values else {
                    return Err(bad("terms takes an array of values"));
                };
                Ok(Subset::Terms {
                    field: field.to_owned(), // ALLOC: one field name.
                    // ALLOC: bounded by the request body (1 MiB).
                    values: values.iter().map(scalar).collect::<Result<_, _>>()?,
                })
            }
            "range" => {
                let (field, bounds) = one_member(body)?;
                let Json::Obj(bounds) = bounds else {
                    return Err(bad("range takes an object of bounds"));
                };
                let (mut gt, mut gte, mut lt, mut lte) = (None, None, None, None);
                for (k, v) in bounds {
                    let slot = match k.as_str() {
                        "gt" => &mut gt,
                        "gte" => &mut gte,
                        "lt" => &mut lt,
                        "lte" => &mut lte,
                        _ => return Err(bad("range takes only gt, gte, lt and lte")),
                    };
                    *slot = Some(scalar(v)?);
                }
                Ok(Subset::Range {
                    field: field.to_owned(), // ALLOC: one field name.
                    gt,
                    gte,
                    lt,
                    lte,
                })
            }
            "exists" => match body {
                Json::Obj(m) => match m.as_slice() {
                    [(k, Json::Str(f))] if k == "field" => Ok(Subset::Exists { field: f.clone() }), // ALLOC: one field name.
                    _ => Err(bad("exists takes only [field]")),
                },
                _ => Err(bad("exists takes an object")),
            },
            "bool" => Self::parse_bool(body, budget),
            other => Err(bad(&format!("may not use [{other}]"))), // ALLOC: error path.
        }
    }

    fn parse_bool(body: &Json, budget: &mut usize) -> Result<Self, String> {
        let Json::Obj(members) = body else {
            return Err(bad("bool takes an object"));
        };
        let (mut all, mut none, mut any) = (Vec::new(), Vec::new(), Vec::new());
        let mut min: Option<usize> = None;
        for (k, v) in members {
            let into = match k.as_str() {
                "must" | "filter" => &mut all,
                "must_not" => &mut none,
                "should" => &mut any,
                "minimum_should_match" => {
                    min = Some(match v {
                        Json::Num(n) => n
                            .parse()
                            .map_err(|_| bad("minimum_should_match must be a whole number"))?,
                        _ => return Err(bad("minimum_should_match must be a whole number")),
                    });
                    continue;
                }
                _ => {
                    return Err(bad(
                        "bool takes only must, filter, must_not, should and minimum_should_match",
                    ));
                }
            };
            match v {
                Json::Arr(items) => {
                    for item in items {
                        into.push(Self::parse_in(item, budget)?);
                    }
                }
                item => into.push(Self::parse_in(item, budget)?),
            }
        }
        // With no required clause, at least one optional one must match,
        // as Lucene's boolean query decides.
        let min_any = min.unwrap_or(usize::from(all.is_empty() && !any.is_empty()));
        Ok(Subset::Bool {
            all,
            none,
            any,
            min_any,
        })
    }

    /// Every field the query names, for the caller to check against the
    /// target's mapping.
    pub fn fields<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            Subset::Term { field, .. }
            | Subset::Terms { field, .. }
            | Subset::Range { field, .. }
            | Subset::Exists { field } => out.push(field),
            Subset::Bool { all, none, any, .. } => {
                for c in all.iter().chain(none).chain(any) {
                    c.fields(out);
                }
            }
        }
    }

    /// Whether `source` matches, each field compared as `kind` says (a
    /// field `kind` does not know matches nothing).
    pub fn matches(&self, source: &Json, kind: &dyn Fn(&str) -> Option<Kind>) -> bool {
        match self {
            Subset::Term { field, value } => any_value(source, field, kind, |k, v| {
                cmp(k, v, value) == Some(std::cmp::Ordering::Equal)
            }),
            Subset::Terms { field, values } => any_value(source, field, kind, |k, v| {
                values
                    .iter()
                    .any(|w| cmp(k, v, w) == Some(std::cmp::Ordering::Equal))
            }),
            Subset::Range {
                field,
                gt,
                gte,
                lt,
                lte,
            } => any_value(source, field, kind, |k, v| {
                use std::cmp::Ordering::{Equal, Greater, Less};
                let ok = |b: &Option<Json>, want: &[std::cmp::Ordering]| {
                    b.as_ref()
                        .is_none_or(|b| cmp(k, v, b).is_some_and(|o| want.contains(&o)))
                };
                ok(gt, &[Greater])
                    && ok(gte, &[Greater, Equal])
                    && ok(lt, &[Less])
                    && ok(lte, &[Less, Equal])
            }),
            Subset::Exists { field } => {
                // An empty string in a number field is indexed as no value.
                any_value(source, field, kind, |k, v| match (k, v) {
                    (_, Json::Null) => false,
                    (Kind::Integral | Kind::Floating, Json::Str(s)) => !s.is_empty(),
                    _ => true,
                })
            }
            Subset::Bool {
                all,
                none,
                any,
                min_any,
            } => {
                all.iter().all(|c| c.matches(source, kind))
                    && !none.iter().any(|c| c.matches(source, kind))
                    && any.iter().filter(|c| c.matches(source, kind)).count() >= *min_any
            }
        }
    }
}

/// Whether any value of `field` in `source` (by dotted path, through
/// objects and arrays) satisfies `pred`.
fn any_value(
    source: &Json,
    field: &str,
    kind: &dyn Fn(&str) -> Option<Kind>,
    pred: impl Fn(&Kind, &Json) -> bool,
) -> bool {
    let Some(k) = kind(field) else {
        return false;
    };
    let mut found = false;
    visit(source, field, &mut |v| {
        if !found && pred(&k, v) {
            found = true;
        }
    });
    found
}

fn visit<'a>(node: &'a Json, path: &str, f: &mut dyn FnMut(&'a Json)) {
    match node {
        Json::Arr(items) => {
            for item in items {
                visit(item, path, f);
            }
        }
        Json::Obj(members) => {
            for (k, v) in members {
                if k == path {
                    leaves(v, f);
                } else if let Some(rest) = path
                    .strip_prefix(k.as_str())
                    .and_then(|r| r.strip_prefix('.'))
                {
                    visit(v, rest, f);
                }
            }
        }
        _ => {}
    }
}

fn leaves<'a>(v: &'a Json, f: &mut dyn FnMut(&'a Json)) {
    match v {
        Json::Arr(items) => {
            for item in items {
                leaves(item, f);
            }
        }
        Json::Obj(_) => {}
        other => f(other),
    }
}

/// `v` (a document value) against `w` (a query value) as `kind` compares
/// them; none when either is not a value of that kind.
fn cmp(kind: &Kind, v: &Json, w: &Json) -> Option<std::cmp::Ordering> {
    match kind {
        Kind::Keyword => match (v, w) {
            (Json::Str(a) | Json::Num(a), Json::Str(b) | Json::Num(b)) => {
                Some(a.as_str().cmp(b.as_str()))
            }
            (Json::Bool(a), Json::Str(b)) => {
                Some(if *a { "true" } else { "false" }.cmp(b.as_str()))
            }
            (Json::Str(a), Json::Bool(b)) => {
                Some(a.as_str().cmp(if *b { "true" } else { "false" }))
            }
            (Json::Bool(a), Json::Bool(b)) => Some(a.cmp(b)),
            _ => None,
        },
        Kind::Integral => match (integer(v), integer(w)) {
            // Exact past 2^53, where a float would round both alike.
            (Some(a), Some(b)) => Some(a.cmp(&b)),
            _ => number(v)?.trunc().partial_cmp(&number(w)?),
        },
        Kind::Floating => number(v)?.partial_cmp(&number(w)?),
        Kind::Date(formats) => {
            let a = millis(formats, v)?;
            let b = millis(formats, w)?;
            Some(a.cmp(&b))
        }
        Kind::Boolean => Some(boolean(v)?.cmp(&boolean(w)?)),
    }
}

fn number(v: &Json) -> Option<f64> {
    match v {
        Json::Num(s) | Json::Str(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn integer(v: &Json) -> Option<i128> {
    match v {
        Json::Num(s) | Json::Str(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// A date's milliseconds as the index reads it: a number too goes through
/// the field's formats, so `epoch_second` reads seconds.
fn millis(formats: &Formats, v: &Json) -> Option<i64> {
    match v {
        Json::Str(s) | Json::Num(s) => formats.parse_millis(s),
        _ => None,
    }
}

fn boolean(v: &Json) -> Option<bool> {
    match v {
        Json::Bool(b) => Some(*b),
        Json::Str(s) if s == "true" => Some(true),
        Json::Str(s) if s == "false" || s.is_empty() => Some(false),
        _ => None,
    }
}

#[cfg(test)]
#[path = "subset_tests.rs"]
mod tests;
