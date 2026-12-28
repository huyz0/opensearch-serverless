//! A parsed query as a Lucene query over an index's mapping.
//!
//! Ported from each builder's `doToQuery` and `AbstractQueryBuilder.toQuery`
//! (server/src/main/java/org/opensearch/index/query/), `MatchQuery.parse`
//! (server/src/main/java/org/opensearch/index/search/MatchQuery.java),
//! `Queries.calculateMinShouldMatch`, `#applyMinimumShouldMatch` and
//! `#fixNegativeQueryIfNeeded`
//! (server/src/main/java/org/opensearch/common/lucene/search/Queries.java),
//! and the field types' `termQuery` and `rangeQuery` (`TextFieldMapper`,
//! `KeywordFieldMapper`, `NumberFieldMapper`, `DateFieldMapper`), at
//! OpenSearch 3.10.0. An unmapped field matches nothing. A failure is the
//! exception Java throws; [`shard_failure`] wraps it as the shard reports it.

use crate::dsl::queries::wildcard_field::Op as WildOp;
use lucene_analysis::Analyzer;
use lucene_search::extended_query::{ExtendedQuery, PointRangeQuery};
use lucene_search::query_visitor::Occur;
use lucene_search::{
    BooleanQuery, BoostQuery, Clause, ConstantScoreQuery, MatchAllDocsQuery, MatchNoDocsQuery,
    TermQuery,
};

use crate::date::DateSpec;
use crate::dsl::{BoolQuery, Operator, Query, Value};
use crate::failure::{Failure, Meta};
use crate::mapping::{FieldType, Mapping};
use crate::numbers;
use crate::numbers_decimal as decimal;

pub(crate) use crate::lucene_range::{date_range, range_in};
pub(crate) use crate::lucene_text::text_query;

/// What a query is built against.
#[derive(Clone, Copy)]
pub struct QueryContext<'a> {
    /// The index's fields.
    pub mapping: &'a Mapping,
    /// The analyzer of `text` fields: the standard analyzer.
    pub analyzer: &'a Analyzer,
    /// The reader's `maxDoc`, which a match-all query covers.
    pub max_doc: i32,
    /// The answers of the query's `knn` nodes, when the search ran them.
    pub knn: Option<&'a crate::knn::KnnResults>,
    /// What analyses a pinned field's text; none on a node that cannot run a
    /// pin, which then refuses a query on such a field.
    pub pinned: Option<&'a dyn crate::pinned::PinnedTokens>,
    /// The analyzers the index defines in `index.analysis`, which analyse a
    /// field that names one as they analysed its documents.
    pub custom: Option<&'a oss_doc::lucene::custom::Registry>,
    /// The instant `now` in date math means; a date math `now` is refused
    /// without one.
    pub now_millis: Option<i64>,
    /// The shard the query runs on, whose name seeds a random score; none
    /// where a query is only checked.
    pub shard: Option<crate::shard_ref::ShardRef<'a>>,
    /// Set when the build reads something that can change before the query
    /// is run again: the time, or a field an extension analyses. A stored
    /// percolator query built so is never narrowed by its terms.
    pub volatile: Option<&'a std::sync::atomic::AtomicBool>,
    /// What the build does with a field the mapping lacks.
    pub unmapped: crate::unmapped::Unmapped,
}

impl QueryContext<'_> {
    /// Records that the build read something that can change.
    pub fn mark_volatile(&self) {
        if let Some(v) = self.volatile {
            v.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// `QueryShardContext.toQuery`'s wrapping: an exception that is not an
/// OpenSearch exception becomes a `query_shard_exception` naming the index.
pub fn shard_failure(f: Failure, index: &str, uuid: &str) -> Failure {
    if f.opensearch {
        // A `QueryShardException` names the index it was thrown on.
        if f.kind == "query_shard_exception" && f.meta.is_empty() {
            return f
                // ALLOC: error path; the index name.
                .with_meta("index", Meta::Str(index.to_owned()))
                // ALLOC: error path; the index uuid.
                .with_meta("index_uuid", Meta::Str(uuid.to_owned()));
        }
        return f;
    }
    // ALLOC: error path; one message.
    let reason = format!("failed to create query: {}", f.reason);
    Failure::opensearch("query_shard_exception", reason)
        // ALLOC: error path; the index name.
        .with_meta("index", Meta::Str(index.to_owned()))
        // ALLOC: error path; the index uuid.
        .with_meta("index_uuid", Meta::Str(uuid.to_owned()))
        .caused_by(f)
}

/// The query to search with: a top-level clause that is not boolean is the
/// one `MUST` clause of one, which scores the same.
pub fn to_lucene(query: &Query, cx: &QueryContext<'_>) -> Result<BooleanQuery, Failure> {
    let query = crate::alias_resolve::resolve_query(query, cx.mapping)?;
    Ok(match build(&query, cx)? {
        Clause::Boolean(b) => *b,
        other => BooleanQuery {
            // ALLOC: one clause.
            must: vec![other],
            ..BooleanQuery::default()
        },
    })
}

/// `AbstractQueryBuilder.toQuery`: the builder's query, boosted unless the
/// boost is 1 or nothing can match.
pub(crate) fn build(query: &Query, cx: &QueryContext<'_>) -> Result<Clause, Failure> {
    let (clause, boost) = match query {
        Query::MatchAll { boost } => (match_all(cx), *boost),
        Query::Term {
            field,
            value,
            boost,
        } => (term(cx, field, value)?, *boost),
        Query::Match {
            field,
            query,
            operator,
            minimum_should_match,
            zero_terms_all,
            boost,
        } => (
            match_query(
                cx,
                field,
                query,
                *operator,
                minimum_should_match.as_deref(),
                *zero_terms_all,
            )?,
            *boost,
        ),
        Query::Range {
            field,
            from,
            to,
            include_lower,
            include_upper,
            boost,
            date,
        } => (
            range_in(
                cx,
                field,
                from.as_ref(),
                to.as_ref(),
                (*include_lower, *include_upper),
                *date,
            )?,
            *boost,
        ),
        Query::Bool(b) => (bool_query(cx, b)?, b.boost),
        Query::More(m) => (crate::dsl::queries::build::to_clause(m, cx)?, m.boost()),
        Query::Named(n) => return build(&n.query, cx),
    };
    if boost == 1.0 || matches!(clause, Clause::MatchNoDocs(_)) {
        return Ok(clause);
    }
    // ALLOC: one box a boosted query, at most one a parsed query.
    Ok(Clause::Boost(Box::new(BoostQuery::new(clause, boost))))
}

pub(crate) fn match_all(cx: &QueryContext<'_>) -> Clause {
    Clause::MatchAllDocs(MatchAllDocsQuery::new(cx.max_doc))
}

pub(crate) fn match_none() -> Clause {
    Clause::MatchNoDocs(MatchNoDocsQuery::new())
}

pub(crate) fn unsupported(what: &str) -> Failure {
    Failure::plain(
        "illegal_argument_exception",
        // ALLOC: error path; one message.
        format!("{what} is not supported by this node yet"),
    )
}

/// The field's type, refusing one this reader does not search.
pub(crate) fn field_type<'m>(
    cx: &QueryContext<'m>,
    field: &str,
) -> Result<Option<&'m FieldType>, Failure> {
    let Some(f) = cx.field(field)? else {
        return Ok(None);
    };
    if f.ty == FieldType::GeoPoint {
        // ALLOC: error path; one message.
        return Err(Failure::opensearch(
            "query_shard_exception",
            format!(
                "Geometry fields do not support exact searching, use dedicated geometry \
                 queries instead: [{field}]"
            ),
        ));
    }
    if let FieldType::Unsupported(_) = &f.ty {
        // ALLOC: error path; one message.
        return Err(unsupported(&format!(
            "searching {} [{field}]",
            f.ty.refusal_name()
        )));
    }
    if !f.indexed {
        // ALLOC: error path; one message.
        return Err(unsupported(&format!(
            "searching the field [{field}], which is not indexed,"
        )));
    }
    Ok(Some(&f.ty))
}

/// `MappedFieldType.termQuery` for each type of the subset.
pub(crate) fn term(cx: &QueryContext<'_>, field: &str, value: &Value) -> Result<Clause, Failure> {
    crate::unmapped::refuse_source(field)?;
    if cx
        .mapping
        .get(field)
        .is_some_and(|f| f.rank_feature.is_some())
    {
        // `RankFeatureFieldType.termQuery`.
        return Err(Failure::plain(
            "illegal_argument_exception",
            "Queries on [rank_feature] fields are not supported",
        ));
    }
    if let Some(f) = cx.mapping.get(field).filter(|f| f.normalizer.is_some()) {
        return crate::lucene_normalized::term(cx, field, f, value);
    }
    let Some(ty) = field_type(cx, field)? else {
        return Ok(match_none());
    };
    // ALLOC: the field name and the term's bytes, once a term query.
    let term_query = || TermQuery::new(field, value.text().as_bytes().to_vec());
    Ok(match ty {
        FieldType::Text => Clause::Term(term_query()),
        FieldType::Wildcard => {
            let text = crate::dsl::queries::wildcard_field::normalised(cx, field, value.text())?;
            crate::dsl::queries::wildcard_field::build(field, WildOp::Term, &text, false)?
        }
        // ALLOC: one box a keyword term query.
        FieldType::Keyword => {
            Clause::ConstantScore(Box::new(ConstantScoreQuery::new(term_query(), 1.0)))
        }
        FieldType::Int { .. } => {
            if numbers::has_decimal_part(value)? {
                return Ok(match_none());
            }
            let v = numbers::parse_int(value)?;
            point(PointRangeQuery::int_range(field, &[v], &[v]))?
        }
        FieldType::Long => {
            if numbers::has_decimal_part(value)? {
                return Ok(match_none());
            }
            let v = numbers::parse_long(value)?;
            point(PointRangeQuery::long_range(field, &[v], &[v]))?
        }
        FieldType::Date => date_range(
            cx,
            field,
            Some(value),
            Some(value),
            (true, true),
            DateSpec::default(),
        )?,
        FieldType::Double => {
            let v = decimal::parse_double(value)?;
            point(decimal::double_points(field, v, v))?
        }
        FieldType::Float => {
            let v = decimal::parse_float(value)?;
            point(decimal::float_points(field, v, v))?
        }
        FieldType::Scaled(bits) => {
            let v = decimal::scaled_long(value, f64::from_bits(*bits))?;
            point(PointRangeQuery::long_range(field, &[v], &[v]))?
        }
        FieldType::HalfFloat => {
            let v = decimal::parse_half(value)?;
            let s = lucene_util::half_float::half_float_to_sortable_short(v);
            point(decimal::half_points(field, s, s))?
        }
        FieldType::Ip => crate::ip_query::term(field, value)?,
        FieldType::Boolean => crate::boolean_query::term(field, value)?,
        FieldType::GeoPoint | FieldType::Unsupported(_) => {
            return Err(unsupported("this field type"));
        }
    })
}

pub(crate) fn point(q: lucene_search::Result<PointRangeQuery>) -> Result<Clause, Failure> {
    let q = q.map_err(|e| {
        // ALLOC: error path; one message.
        Failure::plain("illegal_argument_exception", e.to_string())
    })?;
    // ALLOC: one box a point query.
    Ok(Clause::Extended(Box::new(ExtendedQuery::PointRange(q))))
}

/// `MatchQuery.parse` for the boolean type: a text field's terms combined
/// by the operator, any other field's term query.
pub(crate) fn match_query(
    cx: &QueryContext<'_>,
    field: &str,
    value: &Value,
    operator: Operator,
    minimum_should_match: Option<&str>,
    zero_terms_all: bool,
) -> Result<Clause, Failure> {
    // A keyword with a normalizer is searched as a term of the normalised value.
    if cx
        .mapping
        .get(field)
        .is_some_and(|f| f.normalizer.is_some())
    {
        return term(cx, field, value);
    }
    let Some(ty) = field_type(cx, field)? else {
        return Ok(match_none());
    };
    if *ty != FieldType::Text {
        return term(cx, field, value);
    }
    let occur = match operator {
        Operator::Or => Occur::Should,
        Operator::And => Occur::Must,
    };
    let built = text_query(cx, field, value.text(), occur, false, 0)?;
    let Some(clause) = built else {
        return Ok(if zero_terms_all {
            match_all(cx)
        } else {
            match_none()
        });
    };
    match clause {
        // ALLOC: one box a match query's terms.
        Clause::Boolean(b) => Ok(Clause::Boolean(Box::new(apply_min_should_match(
            *b,
            minimum_should_match,
        )?))),
        other => Ok(other),
    }
}

/// `BoolQueryBuilder.doToQuery`: the clauses in the order `MUST`,
/// `MUST_NOT`, `SHOULD`, `FILTER`; none is match-all; then the minimum
/// should match, and a match-all filter beside a purely negative query.
fn bool_query(cx: &QueryContext<'_>, b: &BoolQuery) -> Result<Clause, Failure> {
    let mut q = BooleanQuery::default();
    let each = |clauses: &[Query]| -> Result<Vec<Clause>, Failure> {
        // ALLOC: one entry a clause, at most MAX_CLAUSES a bool query.
        clauses.iter().map(|c| build(c, cx)).collect()
    };
    q.must = each(&b.must)?;
    q.must_not = each(&b.must_not)?;
    q.should = each(&b.should)?;
    q.filter = each(&b.filter)?;
    let count = q
        .must
        .len()
        .saturating_add(q.must_not.len())
        .saturating_add(q.should.len())
        .saturating_add(q.filter.len());
    if count == 0 {
        return Ok(match_all(cx));
    }
    let mut q = apply_min_should_match(q, b.minimum_should_match.as_deref())?;
    if b.adjust_pure_negative && q.must_not.len() == count {
        q.filter.push(match_all(cx));
    }
    // ALLOC: one box a bool query.
    Ok(Clause::Boolean(Box::new(q)))
}

/// `Queries.applyMinimumShouldMatch`: the spec over the `SHOULD` clauses,
/// set when it asks for at least one.
pub(crate) fn apply_min_should_match(
    mut q: BooleanQuery,
    spec: Option<&str>,
) -> Result<BooleanQuery, Failure> {
    let Some(spec) = spec else {
        return Ok(q);
    };
    let optional = i32::try_from(q.should.len()).unwrap_or(i32::MAX);
    let msm = calculate_min_should_match(optional, spec)?;
    if msm > 0 {
        q.minimum_should_match = usize::try_from(msm).unwrap_or(0);
    }
    Ok(q)
}

/// `Integer.parseInt`.
fn parse_int(text: &str) -> Result<i32, Failure> {
    text.parse().map_err(|_| {
        // ALLOC: error path; one message.
        Failure::plain(
            "number_format_exception",
            format!("For input string: \"{text}\""),
        )
    })
}

/// `Queries.calculateMinShouldMatch`: an integer (negative counts back from
/// the clauses), a percentage (truncated), or conditional `n<spec` parts
/// separated by spaces.
pub fn calculate_min_should_match(optional: i32, spec: &str) -> Result<i32, Failure> {
    let spec = spec.trim();
    let mut result = optional;
    if spec.contains('<') {
        // `spaceAroundLessThanPattern`: whitespace around a `<` goes.
        // ALLOC: one spec a query, as long as its text.
        let mut joined = String::with_capacity(spec.len());
        for (i, part) in spec.split('<').enumerate() {
            if i > 0 {
                joined.truncate(joined.trim_end().len());
                joined.push('<');
                joined.push_str(part.trim_start());
            } else {
                joined.push_str(part);
            }
        }
        for s in joined.split(' ') {
            let mut parts = s.split('<');
            let upper = parse_int(parts.next().unwrap_or(""))?;
            if optional <= upper {
                return Ok(result);
            }
            result = calculate_min_should_match(optional, parts.next().unwrap_or(""))?;
        }
        return Ok(result);
    }
    if spec.contains('%') {
        // The `%` is taken to be last; if it is not, the number fails.
        let end = spec.char_indices().last().map_or(0, |(i, _)| i);
        let percent = parse_int(spec.get(..end).unwrap_or(""))?;
        // ARITH: Java multiplies two ints, wrapping, then scales as a float.
        #[allow(clippy::cast_precision_loss)]
        let calc = (result.wrapping_mul(percent)) as f32 * (1.0 / 100.0);
        // A float in an int's range truncates toward zero, as `(int)` does.
        #[allow(clippy::cast_possible_truncation)]
        let truncated = calc as i32;
        result = if calc < 0.0 {
            result.saturating_add(truncated)
        } else {
            truncated
        };
    } else {
        let calc = parse_int(spec)?;
        result = if calc < 0 {
            result.saturating_add(calc)
        } else {
            calc
        };
    }
    Ok(result.max(0))
}

#[cfg(test)]
#[path = "lucene_query_tests.rs"]
mod tests;
