//! Field aliases and pattern date fields in a search: an alias in a query or a
//! sort is replaced by the path it names before the query is built, and any
//! other part of the body that names an alias, or a date field whose `format`
//! is a pattern (its values print in the default format), is refused rather
//! than read wrongly.
//!
//! The work runs only for an index whose mapping has either, so an index
//! without one pays nothing. A part that is not rewritten is refused by
//! finding the name among its parsed values, which can refuse a value that
//! happens to equal a field name: the refusal is clear and the request can
//! name the target instead.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt::Debug;

use crate::dsl::queries::More;
use crate::dsl::{Query, SearchSource, SortKey};
use crate::failure::Failure;
use crate::mapping::Mapping;

/// The names of an index's field aliases and the paths they stand for.
struct Aliases<'m> {
    mapping: &'m Mapping,
    names: BTreeSet<&'m str>,
    /// The date fields with a pattern format, whose values print in the default format.
    dates: BTreeSet<&'m str>,
}

fn refusal(alias: &str, part: &str) -> Failure {
    Failure::plain(
        "illegal_argument_exception",
        // ALLOC: error path; one message.
        format!(
            "the field alias [{alias}] is not supported in [{part}] yet; name the field it refers to"
        ),
    )
}

impl Aliases<'_> {
    /// Replaces an alias name by its target.
    fn rename(&self, field: &mut String) {
        if let Some(target) = self.mapping.alias_target(field) {
            // ALLOC: one name an aliased field of the query, bounded by the parsed query.
            *field = target.to_owned();
        }
    }

    /// Refuses a part that names an alias or a pattern date field.
    fn refuse_if_named(&self, part: &str, value: &impl Debug) -> Result<(), Failure> {
        self.refuse_names(part, value, true)
    }

    /// Refuses a part that names an alias, and with `dates` a pattern date field.
    fn refuse_names(&self, part: &str, value: &impl Debug, dates: bool) -> Result<(), Failure> {
        // ALLOC: the part's text, once a request on an index with aliases.
        let text = format!("{value:?}");
        // ALLOC: one quoted name an alias, once a part.
        let quoted = |a: &&&str| text.contains(&format!("\"{a}\""));
        if let Some(a) = self.names.iter().find(quoted) {
            return Err(refusal(a, part));
        }
        match self.dates.iter().find(quoted).filter(|_| dates) {
            Some(d) => Err(Failure::plain(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!(
                    "the date field [{d}] has a pattern [format], which is not supported in [{part}] yet"
                ),
            )),
            None => Ok(()),
        }
    }

    fn all(&self, queries: &mut [Query]) -> Result<(), Failure> {
        queries.iter_mut().try_for_each(|q| self.query(q))
    }

    fn query(&self, query: &mut Query) -> Result<(), Failure> {
        match query {
            Query::MatchAll { .. } => {}
            Query::Term { field, .. } | Query::Match { field, .. } | Query::Range { field, .. } => {
                self.rename(field);
            }
            Query::Bool(b) => {
                self.all(&mut b.must)?;
                self.all(&mut b.should)?;
                self.all(&mut b.must_not)?;
                self.all(&mut b.filter)?;
            }
            Query::More(m) => self.more(m)?,
            Query::Named(n) => self.query(&mut n.query)?,
        }
        Ok(())
    }

    fn more(&self, more: &mut More) -> Result<(), Failure> {
        match more {
            More::Terms { field, .. }
            | More::Prefix { field, .. }
            | More::Wildcard { field, .. }
            | More::Regexp { field, .. }
            | More::Fuzzy { field, .. }
            | More::CaseInsensitive { field, .. }
            | More::Exists { field, .. }
            | More::MatchPhrase { field, .. } => self.rename(field),
            More::MatchNone { .. } | More::Ids { .. } => {}
            More::ConstantScore { filter, .. } => self.query(filter)?,
            More::DisMax { queries, .. } => self.all(queries)?,
            More::Boosting {
                positive, negative, ..
            } => {
                self.query(positive)?;
                self.query(negative)?;
            }
            More::FuzzyMatch(m, _) => self.rename(&mut m.field),
            More::MatchBoolPrefix(m, _) => self.rename(&mut m.field),
            More::MatchPhrasePrefix(m, _) => self.rename(&mut m.field),
            More::MultiMatch(m, _) => m.fields.iter_mut().for_each(|(f, _)| self.rename(f)),
            More::Nested(n, _) => self.query(&mut n.query)?,
            other => self.refuse_names("query", other, false)?,
        }
        Ok(())
    }
}

fn aliases(mapping: &Mapping) -> Option<Aliases<'_>> {
    (mapping.has_aliases() || mapping.has_pattern_dates()).then(|| Aliases {
        mapping,
        names: mapping.alias_names(),
        dates: mapping.pattern_date_names(),
    })
}

/// `query` with each field alias replaced by its target; borrowed when the
/// mapping has none.
///
/// # Errors
///
/// `illegal_argument_exception` for a query kind that names an alias and is
/// not rewritten.
pub fn resolve_query<'q>(query: &'q Query, mapping: &Mapping) -> Result<Cow<'q, Query>, Failure> {
    let Some(a) = aliases(mapping).filter(|_| mapping.has_aliases()) else {
        return Ok(Cow::Borrowed(query));
    };
    let mut resolved = query.clone();
    a.query(&mut resolved)?;
    Ok(Cow::Owned(resolved))
}

/// `source` with each field alias in its sort replaced by its target; the
/// parts that read a field and are not rewritten refuse an alias.
///
/// # Errors
///
/// `illegal_argument_exception` naming the part and the alias.
pub fn resolve_source<'s>(
    source: &'s SearchSource,
    mapping: &Mapping,
) -> Result<Cow<'s, SearchSource>, Failure> {
    let Some(a) = aliases(mapping) else {
        return Ok(Cow::Borrowed(source));
    };
    a.refuse_if_named("aggregations", &(&source.aggs, &source.pipelines))?;
    a.refuse_if_named("docvalue_fields", &source.docvalue_fields)?;
    a.refuse_if_named("fields", &source.fields)?;
    a.refuse_if_named("stored_fields", &source.stored_fields)?;
    a.refuse_if_named("_source", &source.source)?;
    a.refuse_if_named("script_fields", &source.script_fields)?;
    a.refuse_if_named("highlight", &source.highlight)?;
    a.refuse_if_named("collapse", &source.collapse)?;
    a.refuse_if_named("suggest", &source.suggest)?;
    a.refuse_if_named("ext", &source.ltr_log)?;
    let mut resolved = source.clone();
    for key in &mut resolved.sort {
        match key {
            SortKey::Field { field, .. } => a.rename(field),
            SortKey::GeoDistance(g) => a.refuse_if_named("sort", g)?,
            SortKey::Score { .. } | SortKey::Script { .. } => {}
        }
    }
    Ok(Cow::Owned(resolved))
}
