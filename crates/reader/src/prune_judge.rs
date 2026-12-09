//! Whether a commit's pruning digest rules a query out: no document of the
//! commit can match it, judged on the query as a shard lowers it.
//!
//! The query is lowered with the index's mapping exactly as the shard's own
//! search lowers it, so a judgement can only be as wrong as the search.
//! Only what must match is followed: a `MUST` or `FILTER` clause, a constant
//! score or boost around one, and a nested boolean of those. A point range
//! on a digested field whose bounds lie wholly outside the field's bounds,
//! a term, terms, prefix or term range outside a keyword's bounds, a field
//! the commit holds nothing of, a term its field's filter lacks, or a clause
//! that matches nothing, rules the
//! query out. Anything else
//! (a `SHOULD`, a `MUST_NOT`, a field the digest does not name, a query the
//! lowering refuses) may match, and the shard is searched.

use lucene_analysis::Analyzer;
use lucene_search::extended_query::{
    ExtendedQuery, MultiTermSource, PointRangeQuery, TermRangeQuery,
};
use lucene_search::{BooleanQuery, Clause};
use oss_format::{DigestBound, DigestField, DigestType, PruningDigest};

use crate::aggs::metric::{Metric, MetricAgg};
use crate::dsl::{Query, SearchSource};
use crate::lucene_query::{QueryContext, to_lucene};
use crate::mapping::Mapping;

/// Whether no document of a commit with `digest` can match `query`, lowered
/// with `mapping` and `analyzer` at the instant `now_millis` the shards
/// lower it at. A search with no query matches everything.
#[must_use]
pub fn excludes(
    query: Option<&Query>,
    mapping: &Mapping,
    analyzer: &Analyzer,
    now_millis: Option<i64>,
    digest: &PruningDigest,
) -> bool {
    let Some(query) = query else {
        return false;
    };
    let cx = QueryContext {
        mapping,
        analyzer,
        // A match-all lowers to every document, never to none.
        max_doc: i32::MAX,
        knn: None,
        pinned: None,
        now_millis,
        shard: None,
        volatile: None,
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    match to_lucene(query, &cx) {
        Ok(lowered) => boolean_excludes(&lowered, digest),
        Err(_) => false,
    }
}

/// Whether a search of `source` may skip a shard its query rules out: its
/// answer would be the same without that shard. Not for a point in time
/// (its shards are frozen), a rescore, suggestions (each shard's terms
/// count, matched or not), or an aggregation that reads
/// documents the query does not match: `global`, `significant_terms`
/// (its background is every document), a `terms` listing terms of no
/// match (`min_doc_count: 0`), or a `scripted_metric` (its reduce sees
/// each shard's state).
#[must_use]
pub fn judgeable(source: &SearchSource) -> bool {
    source.pit.is_none()
        && source.rescore.is_empty()
        && source.suggest.is_none()
        && source.aggs.iter().all(agg_judgeable)
}

fn agg_judgeable(agg: &MetricAgg) -> bool {
    let reads_unmatched = matches!(
        agg.metric,
        Metric::Global | Metric::SignificantTerms | Metric::ScriptedMetric
    ) || agg.terms.as_ref().is_some_and(|t| t.min_doc_count == 0);
    !reads_unmatched && agg.subs.iter().all(agg_judgeable)
}

/// Whether a required clause of `query` matches nothing under `digest`.
fn boolean_excludes(query: &BooleanQuery, digest: &PruningDigest) -> bool {
    query
        .must
        .iter()
        .chain(&query.filter)
        .any(|clause| clause_excludes(clause, digest))
}

/// Whether `clause` matches nothing under `digest`.
fn clause_excludes(clause: &Clause, digest: &PruningDigest) -> bool {
    match clause {
        Clause::MatchNoDocs(_) => true,
        Clause::Boolean(inner) => boolean_excludes(inner, digest),
        Clause::ConstantScore(inner) => clause_excludes(&inner.inner, digest),
        Clause::Boost(inner) => clause_excludes(&inner.inner, digest),
        Clause::Extended(extended) => match extended.as_ref() {
            ExtendedQuery::PointRange(range) => range_excludes(range, digest),
            ExtendedQuery::MultiTerm(multi) => match &multi.source {
                MultiTermSource::Prefix(p) => prefix_excludes(digest, &p.field, &p.prefix),
                MultiTermSource::TermRange(r) => term_range_excludes(digest, r),
                _ => false,
            },
            _ => false,
        },
        Clause::Term(t) if t.field == "_field_names" => {
            std::str::from_utf8(&t.term).is_ok_and(|name| digest.bounds().is_absent(name))
        }
        Clause::Term(t) => term_excludes(digest, &t.field, &t.term),
        Clause::TermInSet(set) => {
            !set.terms.is_empty()
                && set
                    .terms
                    .iter()
                    .all(|t| term_excludes(digest, &set.field, t))
        }
        Clause::Prefix(p) => prefix_excludes(digest, &p.field, &p.prefix),
        Clause::Exists(e) => digest.bounds().is_absent(&e.field),
        _ => false,
    }
}

/// Whether a term of `field` lies outside what the commit holds of it: the
/// field is absent, the term is bytewise outside its keyword bounds, or the
/// field's term filter says the commit has no such term. The lowered term is
/// already analysed as the index analysed it, so the filter answers for any
/// analyzer.
fn term_excludes(digest: &PruningDigest, field: &str, term: &[u8]) -> bool {
    if digest.bounds().is_absent(field) {
        return true;
    }
    if digest
        .bounds()
        .keyword(field)
        .is_some_and(|k| term < k.min.as_bytes() || term > k.max.as_bytes())
    {
        return true;
    }
    digest
        .blooms()
        .field(field)
        .is_some_and(|f| !f.bloom.may_contain(term))
}

/// Whether no string starting with `prefix` can lie in the field's bounds
/// (or the field is absent). Every such string is at least `prefix` and
/// below any string that is above `prefix` without starting with it.
fn prefix_excludes(digest: &PruningDigest, field: &str, prefix: &[u8]) -> bool {
    if digest.bounds().is_absent(field) {
        return true;
    }
    digest.bounds().keyword(field).is_some_and(|k| {
        let (min, max) = (k.min.as_bytes(), k.max.as_bytes());
        prefix > max || (min > prefix && !min.starts_with(prefix))
    })
}

/// Whether the terms between a range's ends all lie outside the field's
/// bounds (or the field is absent).
fn term_range_excludes(digest: &PruningDigest, range: &TermRangeQuery) -> bool {
    if digest.bounds().is_absent(&range.field) {
        return true;
    }
    let Some(k) = digest.bounds().keyword(&range.field) else {
        return false;
    };
    let (min, max) = (k.min.as_bytes(), k.max.as_bytes());
    let below = range
        .upper
        .as_deref()
        .is_some_and(|upper| upper < min || (upper == min && !range.include_upper));
    let above = range
        .lower
        .as_deref()
        .is_some_and(|lower| lower > max || (lower == max && !range.include_lower));
    below || above
}

/// Whether the one-dimensional `range` lies wholly outside its field's
/// digested bounds.
fn range_excludes(range: &PointRangeQuery, digest: &PruningDigest) -> bool {
    if digest.bounds().is_absent(&range.field) {
        return true;
    }
    if range.num_dims != 1 {
        return false;
    }
    let Some(field) = digest.field(&range.field) else {
        return false;
    };
    let width = range.bytes_per_dim;
    if width != width_of(field.ty) {
        return false;
    }
    if field.ty.is_floating() {
        floating_excludes(field, width, &range.lower, &range.upper)
    } else {
        integral_excludes(field, width, &range.lower, &range.upper)
    }
}

/// The bytes a point of a field of type `ty` packs to.
fn width_of(ty: DigestType) -> usize {
    match ty {
        DigestType::Long | DigestType::Date | DigestType::DateNanos | DigestType::Double => 8,
        DigestType::Integer | DigestType::Short | DigestType::Byte | DigestType::Float => 4,
    }
}

/// The signed value a sortable integer of `width` bytes packs, widened.
fn sortable(bytes: &[u8], width: usize) -> Option<i64> {
    match width {
        8 => {
            let raw: [u8; 8] = bytes.try_into().ok()?;
            Some((u64::from_be_bytes(raw) ^ (1 << 63)).cast_signed())
        }
        4 => {
            let raw: [u8; 4] = bytes.try_into().ok()?;
            Some(i64::from(
                (u32::from_be_bytes(raw) ^ (1 << 31)).cast_signed(),
            ))
        }
        _ => None,
    }
}

fn integral_excludes(field: &DigestField, width: usize, lower: &[u8], upper: &[u8]) -> bool {
    let (Some(lower), Some(upper)) = (sortable(lower, width), sortable(upper, width)) else {
        return false;
    };
    let (DigestBound::Int(min), DigestBound::Int(max)) = (field.min, field.max) else {
        return false;
    };
    upper < min || lower > max
}

/// The floating value a sortable point of `width` bytes packs: Lucene's
/// `sortableLongToDouble` and `sortableIntToFloat`.
fn sortable_float(bytes: &[u8], width: usize) -> Option<f64> {
    let bits = sortable(bytes, width)?;
    match width {
        8 => Some(f64::from_bits(
            (bits ^ ((bits >> 63) & i64::MAX)).cast_unsigned(),
        )),
        4 => {
            let bits = i32::try_from(bits).ok()?;
            Some(f64::from(f32::from_bits(
                (bits ^ ((bits >> 31) & i32::MAX)).cast_unsigned(),
            )))
        }
        _ => None,
    }
}

fn floating_excludes(field: &DigestField, width: usize, lower: &[u8], upper: &[u8]) -> bool {
    let (Some(lower), Some(upper)) = (sortable_float(lower, width), sortable_float(upper, width))
    else {
        return false;
    };
    let (Some(min), Some(max)) = (field.min.as_f64(), field.max.as_f64()) else {
        return false;
    };
    if lower.is_nan() || upper.is_nan() {
        return false;
    }
    // The order the points sort in: -0.0 below +0.0.
    upper.total_cmp(&min).is_lt() || lower.total_cmp(&max).is_gt()
}

#[cfg(test)]
#[path = "prune_judge_tests.rs"]
mod tests;
