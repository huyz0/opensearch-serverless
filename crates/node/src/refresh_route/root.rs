//! Plans a bounded refresh before contacting any shard owner.

use std::collections::{BTreeMap, BTreeSet};

use oss_doc::mapping::simple_match;
use oss_mem::{MemoryBudget, Reservation};
use oss_meta::{DescriptorStore, MetaError, Target, validate_index_or_alias};
use oss_rest::{Exception, Meta, Request, RestError};
use oss_writer::bulk::IndexInfo;

use crate::route_util::descriptor_reads::{ReadBudget, reserve, visit_ordered};

mod options;

use options::{Missing, Options, missing};

pub(super) use options::PARAMS;

const NAMES: usize = 256;
const TERMS: usize = 64;
const SHARDS: usize = 1_024;
const INVENTORY_BYTES: usize = 8 << 20;

pub(super) struct Catalog {
    descriptors: DescriptorStore,
    buffer_bytes: usize,
}

impl Catalog {
    pub(super) fn new(descriptors: DescriptorStore, buffer_bytes: usize) -> Self {
        Self {
            descriptors,
            buffer_bytes,
        }
    }

    pub(super) fn plan(&self, req: &mut Request<'_>) -> Result<Vec<ResolvedIndex>, RestError> {
        req.body().reserve(INVENTORY_BYTES)?;
        let options = Options::from_request(req)?;
        let name = req.param("index");
        let name = name.as_deref().unwrap_or_default().trim_end_matches(',');
        let all = name.is_empty() || name == "_all";
        let expression = if all { "*" } else { name };

        // ALLOC: a bounded list of borrowed expressions.
        let expansion = options.open || options.closed;
        let terms = parse_terms(expression, expansion)?;
        let single = terms.len() == 1;
        // LIST: wildcard selectors resolve through one bounded catalog page.
        let catalog = self.list(&terms, &options)?;
        // ALLOC: one borrowed key per listed name or literal term.
        let probes: BTreeSet<_> = catalog
            .iter()
            .map(String::as_str)
            .filter(|key| {
                terms
                    .iter()
                    .any(|term| term.wildcard && simple_match(term.name, key))
            })
            .chain(
                terms
                    .iter()
                    .filter(|term| !term.wildcard)
                    .map(|term| term.name),
            )
            .filter(|name| validate_index_or_alias(name).is_ok())
            .collect();
        // ALLOC: one reference per already admitted unique key.
        let probes: Vec<_> = probes.into_iter().collect();
        let budget = req.body().budget();
        let mut known = self.load(&probes, &budget)?;
        // ALLOC: the admitted concrete names, charged before keeping rows.
        let mut members = BTreeSet::new();
        for term in &terms {
            let matched = if expansion && term.wildcard {
                let mut matched = false;
                for key in &catalog {
                    if simple_match(term.name, key) {
                        matched |= apply_entry(
                            known.get(key.as_str()),
                            key,
                            true,
                            term,
                            &options,
                            &mut members,
                        )?;
                    }
                }
                matched
            } else {
                apply_entry(
                    known.get(term.name),
                    term.name,
                    false,
                    term,
                    &options,
                    &mut members,
                )?
            };
            if matched || all || term.excludes {
                continue;
            }
            if !expansion {
                let allow_missing = if single {
                    options.allow_empty
                } else {
                    options.ignore_missing
                };
                if !allow_missing {
                    return Err(missing(term.name, Missing::Expression));
                }
            } else if (term.wildcard && !options.allow_empty)
                || (!term.wildcard && !options.ignore_missing)
            {
                return Err(missing(term.name, Missing::Literal));
            }
        }
        // ALLOC: one borrowed key per selected member absent from the first round.
        let new_keys: Vec<_> = members
            .iter()
            .map(String::as_str)
            .filter(|name| !known.contains_key(*name))
            .filter(|name| validate_index_or_alias(name).is_ok())
            .collect();
        known.extend(self.load(&new_keys, &budget)?);
        let plan = finish(known, members)?;
        if plan.is_empty() && !options.allow_empty {
            let (name, scope) = if all {
                ("_all", Missing::Deployment)
            } else {
                (expression, Missing::Expression)
            };
            return Err(missing(name, scope));
        }
        Ok(plan)
    }

    fn load(
        &self,
        names: &[&str],
        budget: &MemoryBudget,
    ) -> Result<BTreeMap<String, Entry>, RestError> {
        let mut rows = BTreeMap::new();
        visit_ordered(
            &self.descriptors,
            names,
            ReadBudget {
                budget,
                buffer_bytes: self.buffer_bytes,
                decode_headroom: self.buffer_bytes,
            },
            unavailable,
            |record| build_entry(record, budget),
            |name, entry| {
                // ALLOC: one admitted key and descriptor per selected name.
                rows.insert(name.to_owned(), entry);
                Ok(())
            },
        )?;
        Ok(rows)
    }

    fn list(&self, terms: &[Term<'_>], options: &Options) -> Result<Vec<String>, RestError> {
        let prefix = terms
            .iter()
            .filter(|term| term.wildcard)
            .map(|term| term.name.split_once('*').map_or("", |(prefix, _)| prefix))
            .reduce(common_prefix);
        let Some(prefix) = prefix.filter(|_| options.open) else {
            return Ok(Vec::new());
        };
        // LIST: one raw page covers the wildcard terms.
        match self.descriptors.names_in_raw_page(prefix, NAMES) {
            Ok(names) => Ok(names),
            Err(MetaError::InvalidName(_)) => Ok(Vec::new()),
            Err(MetaError::TooManyMatches { .. }) => {
                Err(bound("a refresh can inspect at most 256 descriptor keys"))
            }
            Err(error) => Err(unavailable(error)),
        }
    }
}

struct Term<'a> {
    name: &'a str,
    wildcard: bool,
    excludes: bool,
}

fn parse_terms(expression: &str, expansion: bool) -> Result<Vec<Term<'_>>, RestError> {
    let mut seen_wildcard = false;
    // ALLOC: at most one slot for each of the admitted selector terms.
    let mut terms = Vec::new();
    for raw in expression.split(',') {
        if terms.len() >= TERMS {
            return Err(bound("a refresh selection can contain at most 64 terms"));
        }
        if raw.starts_with('_') {
            // ALLOC: one exception with the supplied request parameter.
            let description = format!("Invalid index name [{raw}], must not start with '_'.");
            let e = Exception::new("invalid_index_name_exception", description)
                .with_meta("index", Meta::Str(raw.to_owned()))
                .with_meta("index_uuid", Meta::Str("_na_".to_owned()));
            return Err(RestError::exception(400, e));
        }
        let excludes = expansion && seen_wildcard && raw.starts_with('-');
        let name = if excludes {
            raw.strip_prefix('-').unwrap_or(raw)
        } else {
            raw
        };
        let wildcard = name.contains('*');
        seen_wildcard |= wildcard;
        terms.push(Term {
            name,
            wildcard,
            excludes,
        });
    }
    Ok(terms)
}

fn common_prefix<'a>(a: &'a str, b: &str) -> &'a str {
    let end = a
        .chars()
        .zip(b.chars())
        .take_while(|(x, y)| x == y)
        .fold(0usize, |end, (ch, _)| end.saturating_add(ch.len_utf8()));
    a.get(..end).unwrap_or_default()
}

enum Entry {
    Missing,
    Index(Box<ResolvedIndex>, bool),
    Alias(Vec<String>, Reservation),
}

pub(super) struct ResolvedIndex {
    pub(super) info: IndexInfo,
    _held: Reservation,
}

fn apply_entry(
    entry: Option<&Entry>,
    name: &str,
    from_list: bool,
    term: &Term<'_>,
    options: &Options,
    selected: &mut BTreeSet<String>,
) -> Result<bool, RestError> {
    match entry {
        Some(Entry::Index(_, hidden)) => {
            if from_list && *hidden && !options.hidden && !term.name.starts_with('.') {
                return Ok(false);
            }
            select_name(selected, name, term.excludes)?;
        }
        Some(Entry::Alias(members, _held)) => {
            for member in members {
                select_name(selected, member, term.excludes)?;
            }
        }
        Some(Entry::Missing) | None => return Ok(false),
    }
    Ok(true)
}

fn build_entry(target: Target<'_>, budget: &MemoryBudget) -> Result<Entry, RestError> {
    match target {
        Target::Index(record) => {
            let scratch = record.settings.len().saturating_mul(64);
            let layout = record
                .unit_layout
                .map_or(0, |bytes| bytes.len())
                .saturating_mul(16);
            let retained = record
                .settings
                .len()
                .saturating_mul(2)
                .saturating_add(record.name.len())
                .saturating_add(record.uuid.len())
                .saturating_add(layout);
            let held = reserve(budget, retained)?;
            let _scratch = reserve(budget, scratch)?;
            Ok(crate::descriptor_routes::refresh_info(&record).map_or(
                Entry::Missing,
                |(info, hidden)| {
                    // ALLOC: one boxed plan an index admitted, at most NAMES.
                    Entry::Index(Box::new(ResolvedIndex { info, _held: held }), hidden)
                },
            ))
        }
        Target::Alias(alias) => {
            if alias.indices.len() > NAMES {
                return Err(bound("a refresh can select at most 256 concrete indices"));
            }
            let bytes = alias.indices.iter().fold(0usize, |sum, name| {
                sum.saturating_add(name.len())
                    .saturating_add(size_of::<String>())
            });
            let held = reserve(budget, bytes)?;
            // ALLOC: the admitted names recorded by this alias or stream.
            let members = alias
                .indices
                .into_iter()
                .map(|name| name.into_owned())
                .collect();
            Ok(Entry::Alias(members, held))
        }
        Target::Absent => Ok(Entry::Missing),
    }
}

fn finish(
    mut known: BTreeMap<String, Entry>,
    names: BTreeSet<String>,
) -> Result<Vec<ResolvedIndex>, RestError> {
    // ALLOC: at most NAMES admitted index plans.
    let mut result = Vec::with_capacity(names.len());
    let mut shards = 0usize;
    for name in names {
        if let Some(Entry::Index(index, _)) = known.remove(&name) {
            let lanes = index.info.layout.as_ref().map_or_else(
                || usize::try_from(index.info.shards).unwrap_or(usize::MAX),
                |layout| layout.units().len(),
            );
            shards = shards.saturating_add(lanes);
            if shards > SHARDS {
                return Err(bound("a refresh can contact at most 1024 shards"));
            }
            result.push(*index);
        }
    }
    Ok(result)
}

fn select_name(names: &mut BTreeSet<String>, name: &str, excludes: bool) -> Result<(), RestError> {
    if excludes {
        names.remove(name);
    } else if !names.contains(name) {
        if names.len() == NAMES {
            return Err(bound("a refresh can select at most 256 concrete indices"));
        }
        // ALLOC: one concrete index name, bounded by NAMES.
        names.insert(name.to_owned());
    }
    Ok(())
}

fn unavailable(error: MetaError) -> RestError {
    // ALLOC: one storage error before any shard owner is contacted.
    RestError::exception(500, Exception::new("exception", error.to_string()))
}

fn bound(reason: &'static str) -> RestError {
    RestError::exception(429, Exception::new("circuit_breaking_exception", reason))
}
