//! `slice`: `SliceBuilder.fromXContent`, and the filter it adds to the search.
//!
//! A slice keeps the documents whose hash of `_id` (or of a number field) falls in its share of
//! `[0, 1)`: slice `id` of `max` holds `[id/max, (id+1)/max)`. The hash is `random_score`'s
//! without a shard salt, so the slices of one request set are disjoint and together complete
//! whatever the shard count. Which slice a document lands in is this node's, not stock's.

use lucene_engine::function_score::{Combine, ScoreMode};

use crate::dsl::bool_query::BoolQuery;
use crate::dsl::error::DslError;
use crate::dsl::queries::More;
use crate::dsl::queries::function_score::{Entry, Function, FunctionScore};
use crate::dsl::query::Query;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{int_value, text_or_null};

/// A parsed `slice`.
#[derive(Clone, Debug, PartialEq)]
pub struct Slice {
    /// The field the hash reads; `_id` when none is given.
    pub field: Option<String>,
    /// Which slice.
    pub id: u32,
    /// How many slices.
    pub max: u32,
}

/// Slices one scroll or point in time may be split into (`index.max_slices_per_scroll` and
/// `index.max_slices_per_pit` default).
pub const MAX_SLICES: u32 = 1024;

/// `SliceBuilder.fromXContent`: the parser is on the object's start.
pub fn parse(p: &mut Parser<'_>) -> Result<Slice, DslError> {
    let (mut field, mut id, mut max) = (None, -1_i32, -1_i32);
    // ALLOC: empty; a name fills it.
    let mut current = String::new();
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            // ALLOC: one name a slice.
            Some(Kind::FieldName) => current = p.text().to_owned(),
            Some(k) if k.is_value() => match current.as_str() {
                "field" => {
                    // ALLOC: one name a slice.
                    let name = text_or_null(p).unwrap_or_default().to_owned();
                    if name.is_empty() {
                        return Err(failed("field", "field name is null or empty"));
                    }
                    field = Some(name);
                }
                "id" => {
                    id = int_value(p)?;
                    if id < 0 {
                        return Err(failed("id", "id must be greater than or equal to 0"));
                    }
                    if max != -1 && id >= max {
                        return Err(failed("id", "max must be greater than id"));
                    }
                }
                "max" => {
                    max = int_value(p)?;
                    if max <= 1 {
                        return Err(failed("max", "max must be greater than 1"));
                    }
                    if id != -1 && id >= max {
                        return Err(failed("max", "max must be greater than id"));
                    }
                }
                other => return Err(unknown(p, other)),
            },
            Some(_) => return Err(unknown(p, &current)),
        }
    }
    // A slice missing its `id` or `max` keeps stock's -1 and fails the same checks.
    if id < 0 {
        return Err(failed("id", "id must be greater than or equal to 0"));
    }
    if max <= 1 {
        return Err(failed("max", "max must be greater than 1"));
    }
    Ok(Slice {
        field,
        id: id.cast_unsigned(),
        max: max.cast_unsigned(),
    })
}

fn failed(name: &str, reason: &str) -> DslError {
    // ALLOC: error path; one message.
    DslError::illegal(format!("[slice] failed to parse field [{name}]: {reason}"))
}

fn unknown(p: &Parser<'_>, name: &str) -> DslError {
    // ALLOC: error path; one message.
    DslError::parsing(p.location(), format!("[slice] unknown field [{name}]"))
}

/// The seed every slice hashes with: all the slices of a request set must agree on it.
const SEED: i32 = 0x5_1ce;

/// `random_score` of the slice's field, kept only at or above `bound` of the unit interval.
fn at_least(field: &Option<String>, bound: f32) -> Query {
    // ALLOC: the boxes of one bound, two a slice.
    Query::More(Box::new(More::FunctionScore(
        Box::new(FunctionScore {
            query: None,
            // ALLOC: one entry.
            functions: vec![Entry {
                filter: None,
                weight: None,
                function: Some(Function::Random {
                    seed: Some(SEED),
                    field: field.clone(),
                    unsalted: true,
                }),
            }],
            score_mode: ScoreMode::First,
            boost_mode: Combine::Replace,
            max_boost: f32::MAX,
            min_score: Some(bound),
        }),
        1.0,
    )))
}

impl Slice {
    /// `DefaultSearchContext`'s refusal of more slices than `limit_setting` allows.
    pub fn too_many(&self, limit_setting: &str) -> Option<String> {
        (self.max > MAX_SLICES).then(|| {
            // ALLOC: error path; one message.
            format!(
                "The number of slices [{}] is too large. It must be less than [{MAX_SLICES}]. This limit can be set by changing the [index.{limit_setting}] index level setting.",
                self.max
            )
        })
    }

    /// `query` narrowed to this slice's share of the documents.
    pub fn narrow(&self, query: Option<Query>) -> Query {
        let max = f64::from(self.max);
        // The same expression gives the bound a slice ends at and the next begins at, so the
        // slices share each boundary exactly.
        #[allow(clippy::cast_possible_truncation)]
        let bound = |k: u32| (f64::from(k) / max) as f32;
        let mut bool_query = BoolQuery {
            adjust_pure_negative: true,
            boost: 1.0,
            ..BoolQuery::default()
        };
        bool_query.must.extend(query);
        if self.id > 0 {
            bool_query
                .filter
                .push(at_least(&self.field, bound(self.id)));
        }
        // ARITH: `id < max <= i32::MAX`, so the sum cannot overflow.
        #[allow(clippy::arithmetic_side_effects)]
        let next = self.id + 1;
        if next < self.max {
            bool_query.must_not.push(at_least(&self.field, bound(next)));
        }
        // ALLOC: one box a slice.
        Query::Bool(Box::new(bool_query))
    }
}
