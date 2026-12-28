//! `match_phrase` and `multi_match` as Lucene queries: `MatchQuery.parse`
//! of the phrase type, `MultiMatchQuery.parse` with `buildFieldQueries` and
//! `combineGrouped` (server/src/main/java/org/opensearch/index/search/),
//! and `QueryParserHelper.resolveMappingFields`
//! (server/src/main/java/org/opensearch/index/search/QueryParserHelper.java),
//! at OpenSearch 3.10.0.

use std::collections::HashMap;

use lucene_search::query_visitor::Occur;
use lucene_search::{BoostQuery, Clause, DisjunctionMaxQuery};

use crate::dsl::queries::build::simple_match;
use crate::dsl::queries::full_text::{Fuzzy, FuzzyMatch, MultiMatch, MultiType};
use crate::dsl::query::Operator;
use crate::dsl::values::Value;
use crate::failure::Failure;
use crate::lucene_query::{
    QueryContext, apply_min_should_match, field_type, match_all, match_none, match_query, term,
    text_query,
};
use crate::mapping::FieldType;

fn zero_terms(cx: &QueryContext<'_>, all: bool) -> Clause {
    if all { match_all(cx) } else { match_none() }
}

/// `MatchQuery.parse(Type.PHRASE, ...)`: a text field's phrase, any other
/// field's term query.
pub fn phrase(
    cx: &QueryContext<'_>,
    field: &str,
    value: &Value,
    slop: u32,
    zero_terms_all: bool,
) -> Result<Clause, Failure> {
    let Some(ty) = field_type(cx, field)? else {
        return Ok(match_none());
    };
    if *ty != FieldType::Text {
        return term(cx, field, value);
    }
    let built = text_query(cx, field, value.text(), Occur::Must, true, slop)?;
    Ok(built.unwrap_or_else(|| zero_terms(cx, zero_terms_all)))
}

/// `MatchQuery.parse` of type boolean with a `fuzziness` or `lenient`:
/// with a `fuzziness`, each term the text analyses to is a fuzzy query,
/// joined by the operator, and a keyword field's whole text is one. Under
/// `lenient`, a field other than text whose term or fuzzy query fails
/// matches nothing (`newLenientFieldQuery`); this node's own refusals stand.
pub fn fuzzy_match(cx: &QueryContext<'_>, m: &FuzzyMatch) -> Result<Clause, Failure> {
    let built = strict_match(cx, m);
    match built {
        Err(e)
            if m.lenient
                && !e.reason.ends_with("is not supported by this node yet")
                && cx
                    .mapping
                    .get(&m.field)
                    .is_some_and(|f| f.ty != FieldType::Text) =>
        {
            Ok(match_none())
        }
        other => other,
    }
}

/// [`fuzzy_match`] without `lenient`.
fn strict_match(cx: &QueryContext<'_>, m: &FuzzyMatch) -> Result<Clause, Failure> {
    let field = m.field.as_str();
    let Some(fuzziness) = m.fuzziness else {
        return match_query(
            cx,
            field,
            &m.query,
            m.operator,
            m.minimum_should_match.as_deref(),
            m.zero_terms_all,
        );
    };
    let Some(ty) = field_type(cx, field)? else {
        return Ok(match_none());
    };
    let fuzzy = |text: &str| {
        super::build::fuzzy(
            cx,
            field,
            // ALLOC: one string a term, bounded by the analysed text.
            &Value::Str(text.to_owned()),
            fuzziness,
            m.prefix_length,
            m.max_expansions,
            m.transpositions,
        )
    };
    if *ty != FieldType::Text {
        return fuzzy(m.query.text());
    }
    let occur = match m.operator {
        Operator::Or => Occur::Should,
        Operator::And => Occur::Must,
    };
    let Some(clause) = text_query(cx, field, m.query.text(), occur, false, 0)? else {
        return Ok(zero_terms(cx, m.zero_terms_all));
    };
    let swap = |c: Clause| match c {
        Clause::Term(t) => fuzzy(&String::from_utf8_lossy(&t.term)),
        other => Ok(other),
    };
    match clause {
        Clause::Boolean(mut b) => {
            for list in [&mut b.must, &mut b.should, &mut b.must_not, &mut b.filter] {
                for c in std::mem::take(list) {
                    list.push(swap(c)?);
                }
            }
            // ALLOC: one box a match query's terms.
            Ok(Clause::Boolean(Box::new(apply_min_should_match(
                *b,
                m.minimum_should_match.as_deref(),
            )?)))
        }
        other => swap(other),
    }
}

/// `QueryParserHelper.resolveMappingFields`: each name the later boost it
/// was listed with (`fieldsBoosts.put`), patterns expanded over the mapping
/// (types it cannot search left out), unmapped names dropped, and a field
/// two entries resolve to taking the product of their boosts. Java's check
/// for more fields than the clause limit (1,024) cannot fail here: a
/// mapping holds at most `mapping::MAX_FIELDS` (1,000).
pub(crate) fn resolve<'a>(
    cx: &'a QueryContext<'_>,
    listed: &'a [(String, f32)],
) -> Result<Vec<(&'a str, f32)>, Failure> {
    // ALLOC: one entry a listed name, at most MAX_LISTED_FIELDS.
    let mut last: HashMap<&str, f32> = HashMap::with_capacity(listed.len());
    for (name, boost) in listed {
        last.insert(name.as_str(), *boost);
    }
    // ALLOC: one entry a resolved field, at most the mapping's fields.
    let mut out: Vec<(&'a str, f32)> = Vec::new();
    // ALLOC: one entry a resolved field, at most the mapping's fields.
    let mut at: HashMap<&str, usize> = HashMap::new();
    let mut add = |name: &'a str, boost: f32| match at.get(name) {
        Some(&i) => {
            if let Some(entry) = out.get_mut(i) {
                entry.1 *= boost;
            }
        }
        None => {
            at.insert(name, out.len());
            out.push((name, boost));
        }
    };
    for (name, _) in listed {
        // A name listed twice is resolved once, with its later boost.
        let Some(boost) = last.remove(name.as_str()) else {
            continue;
        };
        if name.contains('*') {
            for field in cx.mapping.names() {
                // A pattern leaves out what no term query can search, as
                // `resolveMappingField` drops a field whose `termQuery` throws
                // a `QueryShardException` (a `geo_point`).
                let searchable = cx.mapping.get(field).is_some_and(|f| {
                    !matches!(f.ty, FieldType::Unsupported(_) | FieldType::GeoPoint)
                });
                if searchable && simple_match(name, field) {
                    add(field, boost);
                }
            }
        } else if cx.field(name)?.is_some() {
            add(name, boost);
        }
    }
    Ok(out)
}

/// Whether `e` is a prefix query's refusal of the text itself (synonyms, a
/// trailing character), not of a field.
fn refuses_text(e: &Failure) -> bool {
    e.reason.starts_with("[match_bool_prefix] of a text")
        || e.reason.starts_with("[match_phrase_prefix] of a text")
}

/// `MultiMatchQuery.parse` for the types served.
pub fn multi_match(cx: &QueryContext<'_>, m: &MultiMatch) -> Result<Clause, Failure> {
    let fields = resolve(cx, &m.fields)?;
    if fields.is_empty() {
        return Ok(match_none());
    }
    if m.kind == MultiType::CrossFields {
        let tie_breaker = m.tie_breaker.unwrap_or_else(|| m.kind.tie_breaker());
        return super::cross_fields::build(cx, m, &fields, tie_breaker);
    }
    let all_fields = m.fields.iter().any(|(f, _)| f == "*");
    let lenient = m.lenient.unwrap_or(all_fields);
    // ALLOC: one entry a resolved field, at most the mapping's fields.
    let mut queries = Vec::new();
    for (field, boost) in fields {
        let built = match m.kind {
            MultiType::Phrase => phrase(cx, field, &m.query, m.slop, m.zero_terms_all),
            MultiType::PhrasePrefix => super::phrase_prefix::build(
                cx,
                &super::phrase_prefix::PhrasePrefix {
                    // ALLOC: one name a resolved field.
                    field: field.to_owned(),
                    query: m.query.clone(),
                    slop: m.slop,
                    max_expansions: m.max_expansions,
                    zero_terms_all: m.zero_terms_all,
                },
            ),
            MultiType::BoolPrefix => super::bool_prefix::build(
                cx,
                &super::bool_prefix::BoolPrefix {
                    // ALLOC: one name a resolved field.
                    field: field.to_owned(),
                    query: m.query.clone(),
                    operator: m.operator,
                    minimum_should_match: m.minimum_should_match.clone(),
                    zero_terms_all: m.zero_terms_all,
                },
            ),
            // `CrossFields` returned above; it reads as `best_fields` here.
            MultiType::BestFields | MultiType::MostFields | MultiType::CrossFields => match m.fuzzy
            {
                Some(fuzzy) => fuzzy_match(cx, &fuzzy_of(m, field, fuzzy)),
                None => match_query(
                    cx,
                    field,
                    &m.query,
                    m.operator,
                    m.minimum_should_match.as_deref(),
                    m.zero_terms_all,
                ),
            },
        };
        let query = match built {
            Ok(q) => q,
            // A text this node does not serve the prefix query of is refused
            // whatever `lenient` says: stock serves it on every text field.
            Err(e) if refuses_text(&e) => return Err(e),
            // `newLenientFieldQuery`: the field matches nothing.
            Err(_) if lenient => match_none(),
            Err(e) => return Err(e),
        };
        let query = if boost != 1.0 && !matches!(query, Clause::MatchNoDocs(_)) {
            // ALLOC: one box a boosted field.
            Clause::Boost(Box::new(BoostQuery::new(query, boost)))
        } else {
            query
        };
        queries.push(query);
    }
    let tie_breaker = m.tie_breaker.unwrap_or_else(|| m.kind.tie_breaker());
    // At least one field resolved, and each adds a query.
    Ok(match queries.len() {
        1 => queries.pop().unwrap_or_else(match_none),
        // ALLOC: one box a multi_match over several fields.
        _ => Clause::DisjunctionMax(Box::new(DisjunctionMaxQuery::new(queries, tie_breaker))),
    })
}

/// The `match` with `fuzziness` that `MultiMatchQuery` builds over `field`.
fn fuzzy_of(m: &MultiMatch, field: &str, fuzzy: Fuzzy) -> FuzzyMatch {
    FuzzyMatch {
        // ALLOC: one name a resolved field.
        field: field.to_owned(),
        query: m.query.clone(),
        operator: m.operator,
        minimum_should_match: m.minimum_should_match.clone(),
        zero_terms_all: m.zero_terms_all,
        fuzziness: Some(fuzzy.fuzziness),
        lenient: false,
        prefix_length: fuzzy.prefix_length,
        max_expansions: m.max_expansions,
        transpositions: fuzzy.transpositions,
    }
}
