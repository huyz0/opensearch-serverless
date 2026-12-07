//! Admitted descriptor reads for a bounded shard page.

use std::collections::BTreeSet;

use oss_mem::{MemoryBudget, Reservation};
use oss_meta::{DescriptorStore, Target};
use oss_rest::{Request, RestError};

use super::descriptor_reads::{ReadBudget, reserve, visit_ordered};
use super::{MAX_TARGETS, PageIndex, unavailable};

pub(super) struct Admitted<T> {
    pub(super) value: T,
    _charge: Reservation,
}

pub(super) enum Record {
    Index(Admitted<PageIndex>),
    Alias(Admitted<Vec<String>>),
    Other,
}

impl Record {
    fn read(
        target: Target<'_>,
        budget: &MemoryBudget,
        expand_aliases: bool,
    ) -> Result<Self, RestError> {
        match target {
            Target::Index(record) => {
                let charge = reserve(budget, PageIndex::bound(&record))?;
                Ok(Self::Index(Admitted {
                    value: PageIndex::from_record(&record),
                    _charge: charge,
                }))
            }
            Target::Alias(alias) if expand_aliases => {
                if alias.indices.len() > MAX_TARGETS {
                    return Err(too_many_targets());
                }
                let bytes = alias.indices.iter().fold(0usize, |n, name| {
                    n.saturating_add(64usize.saturating_add(name.len()))
                });
                let charge = reserve(budget, bytes)?;
                // ALLOC: at most MAX_TARGETS owned member names, reserved before cloning.
                let mut members = Vec::with_capacity(alias.indices.len());
                members.extend(alias.indices.into_iter().map(std::borrow::Cow::into_owned));
                Ok(Self::Alias(Admitted {
                    value: members,
                    _charge: charge,
                }))
            }
            _ => Ok(Self::Other),
        }
    }
}

pub(super) fn read_records(
    store: &DescriptorStore,
    candidates: &[&str],
    budget: &MemoryBudget,
    buffer_bytes: usize,
    expand_aliases: bool,
    visit: impl FnMut(&str, Record) -> Result<bool, RestError>,
) -> Result<(), RestError> {
    visit_ordered(
        store,
        candidates,
        ReadBudget {
            budget,
            buffer_bytes,
            // Used only to preselect the number of readers. Each decode is admitted.
            decode_headroom: 128 << 10,
        },
        |error| unavailable(&error),
        |target| Record::read(target, budget, expand_aliases),
        visit,
    )
}

pub(super) fn too_many_targets() -> RestError {
    RestError::illegal_argument("too many index targets for a shard page")
}

pub(super) struct Selection {
    pub(super) names: BTreeSet<String>,
    pub(super) inspected: usize,
}

impl Selection {
    pub(super) fn from_expression(
        store: &DescriptorStore,
        req: &mut Request<'_>,
        expression: &str,
    ) -> Result<Self, RestError> {
        let mut out = Self {
            names: BTreeSet::new(),
            inspected: 0,
        };
        let mut patterns = BTreeSet::new();
        for name in expression
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            if let Some(prefix) = super::prefix(name) {
                if !patterns.insert(prefix) {
                    continue;
                }
                out.inspect(1)?;
                let left = MAX_TARGETS.saturating_sub(out.inspected);
                if left == 0 {
                    return Err(too_many_targets());
                }
                let (keys, next, inspected) = store
                    .raw_names_after(prefix, None, left)
                    .map_err(|error| unavailable(&error))?;
                if next.is_some() {
                    return Err(too_many_targets());
                }
                out.inspect(inspected)?;
                for key in keys {
                    if oss_meta::validate_index_or_alias(&key).is_ok() {
                        out.insert(req, &key)?;
                    }
                }
            } else if name.contains(['*', '?']) {
                return Err(RestError::illegal_argument(
                    "only a trailing wildcard is supported for a shard page",
                ));
            } else if !out.names.contains(name) {
                out.inspect(1)?;
                out.insert(req, name)?;
            }
        }
        Ok(out)
    }

    fn insert(&mut self, req: &mut Request<'_>, name: &str) -> Result<(), RestError> {
        if !self.names.contains(name) {
            req.body().reserve(96usize.saturating_add(name.len()))?;
            // ALLOC: one validated or literal candidate name, reserved above.
            self.names.insert(name.to_owned());
        }
        Ok(())
    }

    fn inspect(&mut self, count: usize) -> Result<(), RestError> {
        self.inspected = self.inspected.saturating_add(count);
        if self.inspected > MAX_TARGETS {
            return Err(too_many_targets());
        }
        Ok(())
    }
}
