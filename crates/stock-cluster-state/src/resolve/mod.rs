//! Index expressions resolved to concrete index names against a state, as
//! the Java's `IndexNameExpressionResolver.concreteIndexNames` does: names,
//! `_all` and `*`, `*` patterns, exclusions after a pattern, aliases, data
//! streams, hidden and closed indices, by the request's options. Date math
//! is refused by name, not resolved.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/metadata/IndexNameExpressionResolver.java`
//! and `server/src/main/java/org/opensearch/common/regex/Glob.java` at
//! 3.10.0.

mod lookup;
mod wildcard;

use std::collections::BTreeSet;

use crate::state::ClusterState;

use lookup::{Abstraction, Lookup};

/// `IndicesOptions`, as the resolver reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// A missing name is skipped, not an error.
    pub ignore_unavailable: bool,
    /// Resolving to no index is not an error.
    pub allow_no_indices: bool,
    /// Aliases are not resolved; one named is an error.
    pub ignore_aliases: bool,
    /// One name may stand for several indices.
    pub allow_aliases_to_multiple_indices: bool,
    /// A closed index is an error, not resolved.
    pub forbid_closed_indices: bool,
    /// A frozen index is left out.
    pub ignore_throttled: bool,
    /// Patterns expand to open indices.
    pub expand_open: bool,
    /// Patterns expand to closed indices.
    pub expand_closed: bool,
    /// Patterns expand to hidden indices and aliases.
    pub expand_hidden: bool,
    /// Data streams resolve to their backing indices (the request's
    /// `includeDataStreams()`).
    pub include_data_streams: bool,
}

/// Why names did not resolve, as the Java's first resolution error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    /// `IndexNotFoundException`: the name, when there is one, and the
    /// reason Java gives (`no such index` or `no indices exist`).
    IndexNotFound {
        /// The index, when Java names one.
        index: Option<String>,
        /// The message's reason.
        reason: &'static str,
    },
    /// `InvalidIndexNameException` for `index` with `reason`.
    InvalidIndexName {
        /// The name.
        index: String,
        /// Why.
        reason: &'static str,
    },
    /// `IndexClosedException` for the index named.
    IndexClosed(String),
    /// `IllegalArgumentException` with its message.
    IllegalArgument(String),
    /// What this port does not resolve, named, to be refused rather than
    /// answered differently from the Java.
    Unsupported(String),
}

impl ResolveError {
    /// The Java exception's simple class name and message.
    pub fn java(&self) -> (&'static str, String) {
        match self {
            Self::IndexNotFound { index, reason } => {
                let name = index.as_deref().unwrap_or("null");
                // ALLOC: one message per refused request.
                let message = if *reason == NO_INDICES_EXIST {
                    format!("no such index [{name}] and {NO_INDICES_EXIST}")
                } else {
                    format!("no such index [{name}]")
                };
                ("IndexNotFoundException", message)
            }
            Self::InvalidIndexName { index, reason } => (
                "InvalidIndexNameException",
                // ALLOC: one message per refused request.
                format!("Invalid index name [{index}], {reason}"),
            ),
            Self::IndexClosed(_) => ("IndexClosedException", "closed".to_owned()),
            Self::IllegalArgument(message) => ("IllegalArgumentException", message.clone()),
            Self::Unsupported(message) => ("IllegalArgumentException", message.clone()),
        }
    }
}

const ALL: &str = "_all";
const NO_SUCH_INDEX: &str = "no such index";
const NO_INDICES_EXIST: &str = "no indices exist";

/// The concrete index names `expressions` stand for in `state` under
/// `options`, sorted; none means every index.
///
/// # Errors
///
/// The first resolution error, as the Java throws it.
pub fn concrete_index_names(
    state: &ClusterState,
    options: &Options,
    expressions: &[String],
) -> Result<Vec<String>, ResolveError> {
    let all = [ALL.to_owned()];
    let expressions = if expressions.is_empty() {
        &all[..]
    } else {
        expressions
    };
    if let Some(math) = expressions
        .iter()
        .find(|e| e.starts_with('<') && e.ends_with('>'))
    {
        // ALLOC: one message per refused request.
        return Err(ResolveError::Unsupported(format!(
            "date math [{math}] is not resolved by this node"
        )));
    }
    let lookup = Lookup::of(state);
    let mut errors = Vec::new();
    let resolved = wildcard::resolve(&lookup, options, expressions, &mut errors);
    let fail_no_indices = if expressions.len() == 1 {
        !options.allow_no_indices
    } else {
        !options.ignore_unavailable
    };
    if resolved.is_empty() {
        if !options.allow_no_indices {
            errors.push(ResolveError::IndexNotFound {
                index: None,
                reason: if expressions.len() == 1 && expressions[0] == ALL {
                    NO_INDICES_EXIST
                } else {
                    NO_SUCH_INDEX
                },
            });
        }
        return first(errors).map(|()| Vec::new());
    }
    let mut concrete = BTreeSet::new();
    for expression in &resolved {
        let Some(abstraction) = lookup.get(expression) else {
            if fail_no_indices {
                errors.push(not_found(expression));
            }
            continue;
        };
        match abstraction {
            Abstraction::Alias { .. } if options.ignore_aliases => {
                if fail_no_indices {
                    errors.push(aliases_not_supported(expression));
                }
                continue;
            }
            Abstraction::DataStream { .. } if !options.include_data_streams => continue,
            _ => {}
        }
        let indices = abstraction.indices();
        if indices.len() > 1 && !options.allow_aliases_to_multiple_indices {
            // ALLOC: one message per refused request.
            errors.push(ResolveError::IllegalArgument(format!(
                "{} [{expression}] has more than one index associated with it [{}], can't execute a single index op",
                abstraction.display_name(),
                indices.iter().map(|i| i.name.as_str()).collect::<Vec<_>>().join(", ")
            )));
            continue;
        }
        for index in indices {
            match track(options, index) {
                Ok(true) => {
                    // ALLOC: one name per concrete index resolved.
                    concrete.insert(index.name.clone());
                }
                Ok(false) => {}
                // The Java catches only `IndexClosedException` here; what
                // else it throws wins over the errors before it.
                Err(e @ ResolveError::IndexClosed(_)) => errors.push(e),
                Err(e) => return Err(e),
            }
        }
    }
    if !options.allow_no_indices && concrete.is_empty() {
        errors.push(ResolveError::IndexNotFound {
            index: None,
            reason: NO_SUCH_INDEX,
        });
    }
    first(errors)?;
    Ok(concrete.into_iter().collect())
}

fn first(errors: Vec<ResolveError>) -> Result<(), ResolveError> {
    errors.into_iter().next().map_or(Ok(()), Err)
}

/// `shouldTrackConcreteIndex`.
fn track(
    options: &Options,
    index: &crate::metadata::index::IndexMetadata,
) -> Result<bool, ResolveError> {
    if index.state == lookup::CLOSED {
        if options.forbid_closed_indices && !options.ignore_unavailable {
            if options.expand_closed && !options.expand_open && !options.expand_hidden {
                return Err(ResolveError::IllegalArgument(
                    "To expand [CLOSE] wildcard, please set forbid_closed_indices to `false`"
                        .to_owned(),
                ));
            }
            // ALLOC: the name, once per refused request.
            return Err(ResolveError::IndexClosed(index.name.clone()));
        }
        return Ok(!options.forbid_closed_indices && add_index(options, index));
    }
    Ok(add_index(options, index))
}

/// `addIndex`: a frozen index is left out when throttled ones are ignored.
fn add_index(options: &Options, index: &crate::metadata::index::IndexMetadata) -> bool {
    !(options.ignore_throttled && index.settings.get("index.frozen") == Some("true"))
}

fn not_found(expression: &str) -> ResolveError {
    ResolveError::IndexNotFound {
        // ALLOC: the name, once per refused request.
        index: Some(expression.to_owned()),
        reason: if expression == ALL {
            NO_INDICES_EXIST
        } else {
            NO_SUCH_INDEX
        },
    }
}

/// The wildcard step's `indexNotFoundException`: never "no indices exist".
fn plain_not_found(expression: &str) -> ResolveError {
    ResolveError::IndexNotFound {
        // ALLOC: the name, once per refused request.
        index: Some(expression.to_owned()),
        reason: NO_SUCH_INDEX,
    }
}

fn aliases_not_supported(expression: &str) -> ResolveError {
    // ALLOC: one message per refused request.
    ResolveError::IllegalArgument(format!(
        "The provided expression [{expression}] matches an alias, specify the corresponding concrete indices instead."
    ))
}

/// `Glob.globMatch`: `*` matches any run of characters.
pub fn simple_match(pattern: &str, name: &str) -> bool {
    let (p, s) = (pattern.as_bytes(), name.as_bytes());
    let (mut si, mut pi, mut matched, mut star) = (0usize, 0usize, 0usize, None::<usize>);
    while si < s.len() {
        if p.get(pi).is_some_and(|c| Some(c) == s.get(si)) {
            si = si.saturating_add(1);
            pi = pi.saturating_add(1);
        } else if p.get(pi) == Some(&b'*') {
            star = Some(pi);
            matched = si;
            pi = pi.saturating_add(1);
        } else if let Some(at) = star {
            pi = at.saturating_add(1);
            matched = matched.saturating_add(1);
            si = matched;
        } else {
            return false;
        }
    }
    let stars = p
        .get(pi..)
        .unwrap_or_default()
        .iter()
        .take_while(|c| **c == b'*')
        .count();
    pi.saturating_add(stars) == p.len()
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
