//! `WildcardExpressionResolver`: `_all`, `*` and `*` patterns expanded to
//! names, exclusions after a pattern taken out, and missing plain names
//! reported unless unavailable ones are ignored.

use std::collections::BTreeSet;

use super::lookup::{Abstraction, CLOSED, Lookup};
use super::{ALL, Options, ResolveError, aliases_not_supported, plain_not_found, simple_match};

/// `IndexMetadata.State.OPEN`'s id.
const OPEN: u8 = 0;

/// `resolve`: `expressions` with every pattern expanded.
pub(super) fn resolve(
    lookup: &Lookup<'_>,
    options: &Options,
    expressions: &[String],
    errors: &mut Vec<ResolveError>,
) -> Vec<String> {
    if !options.expand_closed && !options.expand_open {
        // ALLOC: the request's own names, once per resolution.
        return expressions.to_vec();
    }
    if trivial(expressions) {
        let mut out: BTreeSet<String> = trivial_indices(lookup, options);
        if options.include_data_streams {
            let streams = lookup
                .iter()
                .filter(|(_, a)| matches!(a, Abstraction::DataStream { .. }));
            let first = expressions.first().map_or(ALL, String::as_str);
            out.extend(expand(options, streams, first));
        }
        return out.into_iter().collect();
    }
    match inner(lookup, options, expressions, errors) {
        None => expressions.to_vec(),
        Some(set) => set.into_iter().collect(),
    }
}

/// `isEmptyOrTrivialWildcard`.
fn trivial(expressions: &[String]) -> bool {
    expressions.is_empty()
        || (expressions.len() == 1 && (expressions[0] == ALL || expressions[0] == "*"))
}

/// `resolveEmptyOrTrivialWildcard`: the state's indices the options
/// expand to, hidden ones only when asked.
fn trivial_indices(lookup: &Lookup<'_>, options: &Options) -> BTreeSet<String> {
    lookup
        .indices()
        .filter(|i| options.expand_hidden || i.settings.get("index.hidden") != Some("true"))
        .filter(|i| {
            if i.state == CLOSED {
                options.expand_closed
            } else {
                options.expand_open
            }
        })
        // ALLOC: one name per index of the state, once per resolution.
        .map(|i| i.name.clone())
        .collect()
}

/// `innerResolve`: `None` when no expression needed expanding.
fn inner(
    lookup: &Lookup<'_>,
    options: &Options,
    expressions: &[String],
    errors: &mut Vec<ResolveError>,
) -> Option<BTreeSet<String>> {
    let mut result: Option<BTreeSet<String>> = None;
    let mut wildcard_seen = false;
    for (i, expression) in expressions.iter().enumerate() {
        if expression.is_empty() {
            errors.push(plain_not_found(expression));
            continue;
        }
        if expression.starts_with('_') {
            // ALLOC: the name, once per refused request.
            errors.push(ResolveError::InvalidIndexName {
                index: expression.clone(),
                reason: "must not start with '_'.",
            });
        }
        if exists(options, lookup.get(expression.as_str())) {
            if let Some(result) = result.as_mut() {
                // ALLOC: one name per expression, once per resolution.
                result.insert(expression.clone());
            }
            continue;
        }
        let (add, expression) = match expression.strip_prefix('-') {
            Some(rest) if wildcard_seen => (false, rest),
            _ => (true, expression.as_str()),
        };
        // ALLOC: the names before the first expanded one, once.
        let result = result.get_or_insert_with(|| expressions.iter().take(i).cloned().collect());
        if !expression.contains('*') {
            if !options.ignore_unavailable && !exists(options, lookup.get(expression)) {
                match lookup.get(expression) {
                    Some(Abstraction::Alias { .. }) => {
                        errors.push(aliases_not_supported(expression));
                    }
                    _ => errors.push(plain_not_found(expression)),
                }
            }
            if add {
                result.insert(expression.to_owned());
            } else {
                result.remove(expression);
            }
            continue;
        }
        let matched: Vec<_> = matches(lookup, options, expression).collect();
        let empty = matched.is_empty();
        let expanded = expand(options, matched.into_iter(), expression);
        if add {
            result.extend(expanded);
        } else {
            for name in &expanded {
                result.remove(name);
            }
        }
        if !options.allow_no_indices && empty {
            errors.push(plain_not_found(expression));
        }
        wildcard_seen = true;
    }
    result
}

/// `aliasOrIndexExists`: an index, an alias where aliases count, or a data
/// stream where they are included.
fn exists(options: &Options, abstraction: Option<&Abstraction<'_>>) -> bool {
    match abstraction {
        None => false,
        Some(Abstraction::Alias { .. }) => !options.ignore_aliases,
        Some(Abstraction::DataStream { .. }) => options.include_data_streams,
        Some(Abstraction::Index(_)) => true,
    }
}

/// `matches` and `filterIndicesLookup`: the names `expression` matches
/// that the options let through.
fn matches<'l, 's>(
    lookup: &'l Lookup<'s>,
    options: &'l Options,
    expression: &'l str,
) -> impl Iterator<Item = (&'s str, &'l Abstraction<'s>)> {
    lookup.iter().filter(move |(name, abstraction)| {
        let kind_ok = match abstraction {
            Abstraction::Alias { .. } => !options.ignore_aliases,
            Abstraction::DataStream { .. } => options.include_data_streams,
            Abstraction::Index(_) => true,
        };
        kind_ok && (expression == "*" || simple_match(expression, name))
    })
}

/// `expand`: the indices the matches stand for, hidden ones only when
/// asked or matched by a pattern that starts with a dot as they do, and
/// none in the excluded state.
fn expand<'a, 's: 'a>(
    options: &Options,
    matches: impl Iterator<Item = (&'s str, &'a Abstraction<'s>)>,
    expression: &str,
) -> BTreeSet<String> {
    let exclude = match (options.expand_open, options.expand_closed) {
        (true, false) => Some(CLOSED),
        (false, true) => Some(OPEN),
        _ => None,
    };
    let mut out = BTreeSet::new();
    for (name, abstraction) in matches {
        let implicit =
            name.starts_with('.') && expression.starts_with('.') && expression.contains('*');
        if abstraction.hidden() && !options.expand_hidden && !implicit {
            continue;
        }
        for index in abstraction.indices() {
            if exclude != Some(index.state) {
                // ALLOC: one name per index matched, once per resolution.
                out.insert(index.name.clone());
            }
        }
    }
    out
}
