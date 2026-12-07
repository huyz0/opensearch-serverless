//! Bounded selection for the stock data stream inventory.

use std::collections::BTreeMap;

use oss_doc::mapping::simple_match;
use oss_meta::validate_index_or_alias;
use oss_rest::{Exception, Meta, RestError};

use super::refuse;

pub(super) const MAX_KEYS: usize = 256;
const MAX_TERMS: usize = 64;

struct Term<'a> {
    name: &'a str,
    wildcard: bool,
    removes: bool,
}

pub(super) struct Selection<'a> {
    terms: Vec<Term<'a>>,
    prefix: Option<&'a str>,
}

impl<'a> Selection<'a> {
    pub(super) fn parse(name: &'a str) -> Result<Self, RestError> {
        let name = name.trim_end_matches(',');
        let name = if name.is_empty() || name == "_all" {
            "*"
        } else {
            name
        };
        // ALLOC: at most MAX_TERMS selector terms borrowing the request.
        let mut terms = Vec::new();
        let mut prefix = None;
        for raw in name.split(',') {
            if terms.len() == MAX_TERMS {
                return Err(too_wide(
                    "a data stream selection can contain at most 64 terms",
                ));
            }
            let removes = prefix.is_some() && raw.starts_with('-');
            let name = if removes {
                raw.strip_prefix('-').unwrap_or(raw)
            } else {
                raw
            };
            let wildcard = name.contains('*');
            if wildcard && !removes {
                let head = name.split_once('*').map_or("", |(head, _)| head);
                prefix = Some(prefix.map_or(head, |seen| shared_prefix(seen, head)));
            }
            terms.push(Term {
                name,
                wildcard,
                removes,
            });
        }
        Ok(Self { terms, prefix })
    }

    pub(super) fn discovery_prefix(&self) -> Option<&str> {
        self.prefix
    }

    pub(super) fn is_single_name(&self) -> bool {
        self.prefix.is_none() && self.terms.len() == 1
    }

    pub(super) fn select<'s>(&'s self, catalog: &'s [String]) -> Vec<&'s str> {
        // ALLOC: up to MAX_KEYS catalog names and MAX_TERMS literals, borrowed.
        let mut found: Vec<&str> = Vec::new();
        for term in &self.terms {
            let name = term.name;
            if term.wildcard {
                if term.removes {
                    found.retain(|matched| !simple_match(name, matched));
                } else {
                    for candidate in catalog {
                        if simple_match(name, candidate) && !found.contains(&candidate.as_str()) {
                            found.push(candidate.as_str());
                        }
                    }
                }
            } else if term.removes {
                found.retain(|matched| *matched != name);
            } else if self.prefix.is_none() || !found.contains(&name) {
                found.push(name);
            }
        }
        found.sort_unstable_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        found
    }

    pub(super) fn lookup_names<'s>(&'s self, selected: &[&'s str]) -> BTreeMap<&'s str, bool> {
        // ALLOC: one bounded map slot per selected name and per literal.
        let mut wanted: BTreeMap<_, _> = selected.iter().map(|&name| (name, true)).collect();
        for term in self.terms.iter().filter(|term| !term.wildcard) {
            wanted.entry(term.name).or_insert(false);
        }
        wanted
    }

    pub(super) fn invalid_prefix(&self) -> Option<(Vec<&str>, RestError)> {
        let (end, error) = self.terms.iter().enumerate().find_map(|(index, term)| {
            if !term.removes && term.name.starts_with('_') {
                Some((index, underlined(term.name)))
            } else if !term.wildcard && validate_index_or_alias(term.name).is_err() {
                Some((index, missing(term.name)))
            } else {
                None
            }
        })?;

        // ALLOC: one borrowed name per distinct literal before the invalid term.
        // Wildcard terms cannot fail when they match nothing.
        let mut names = Vec::new();
        for term in self.terms.iter().take(end).filter(|term| !term.wildcard) {
            if !names.contains(&term.name) {
                names.push(term.name);
            }
        }
        Some((names, error))
    }

    pub(super) fn validate_literals(&self, exists: impl Fn(&str) -> bool) -> Result<(), RestError> {
        for term in &self.terms {
            if !term.wildcard && !exists(term.name) {
                return Err(missing(term.name));
            }
        }
        Ok(())
    }
}

fn shared_prefix<'a>(a: &'a str, b: &str) -> &'a str {
    let bytes = a
        .chars()
        .zip(b.chars())
        .take_while(|(a, b)| a == b)
        .fold(0usize, |size, (c, _)| size.saturating_add(c.len_utf8()));
    a.get(..bytes).unwrap_or_default()
}

pub(super) fn too_wide(reason: &'static str) -> RestError {
    refuse(429, "circuit_breaking_exception", reason)
}

pub(super) fn missing(name: &str) -> RestError {
    // ALLOC: one error with the bounded supplied index name and metadata.
    let e = Exception::new(
        "index_not_found_exception",
        format!("no such index [{name}]"),
    )
    .with_meta("index", Meta::Str(name.to_owned()))
    .with_meta("resource.id", Meta::Str(name.to_owned()))
    .with_meta("resource.type", Meta::Str("index_or_alias".to_owned()))
    .with_meta("index_uuid", Meta::Str("_na_".to_owned()));
    RestError::exception(404, e)
}

fn underlined(name: &str) -> RestError {
    // ALLOC: one error with the bounded supplied index name and metadata.
    let e = Exception::new(
        "invalid_index_name_exception",
        format!("Invalid index name [{name}], must not start with '_'."),
    )
    .with_meta("index", Meta::Str(name.to_owned()))
    .with_meta("index_uuid", Meta::Str("_na_".to_owned()));
    RestError::exception(400, e)
}
