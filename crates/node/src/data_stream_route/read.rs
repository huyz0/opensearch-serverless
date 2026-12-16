//! Admits and prepares data stream metadata before starting the response.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};

use oss_mem::{MemoryBudget, Reservation};
use oss_meta::{MetaError, Target, validate_index_or_alias};
use oss_rest::{JSON, Request, Response, RestError};

use super::selection::{MAX_KEYS, Selection, missing, too_wide};
use super::{DataStreamService, read_failed, render};
use crate::route_util::descriptor_reads::{
    ReadBudget, reserve, visit_ordered, visit_ordered_with_key,
};

const MAX_WIDE_BACKING: usize = 1_024;
const CATALOG_BYTES: usize = 8 << 20;
const EMPTY: &[u8] = br#"{"data_streams":[]}"#;

enum Entry {
    Missing,
    Other,
    Stream {
        row: render::Row,
        _storage: Reservation,
    },
}

impl DataStreamService {
    /// Reads the metadata of the streams selected by either GET route.
    pub fn get(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        req.body().reserve(CATALOG_BYTES)?;
        let asked = req.path_param("name").or_else(|| req.param("name"));
        let body = req.body();
        let selection = Selection::parse(asked.as_deref().unwrap_or_default())?;
        let budget = body.budget();
        if let Some((prefix, error)) = selection.invalid_prefix() {
            self.validate_prefix(&prefix, &budget)?;
            return Err(error);
        }
        let catalog = self.list_for(&selection)?;
        let selected = selection.select(&catalog);
        let wanted = selection.lookup_names(&selected);
        // ALLOC: keys already admitted by the raw catalog and literal selector limit.
        let probes: Vec<_> = wanted
            .keys()
            .copied()
            .filter(|name| validate_index_or_alias(name).is_ok())
            .collect();
        let limit = if selection.is_single_name() {
            usize::MAX
        } else {
            MAX_WIDE_BACKING
        };
        let remaining = AtomicUsize::new(limit);
        // ALLOC: one ordered projection per admitted descriptor candidate.
        let mut rows = Vec::with_capacity(probes.len());
        visit_ordered_with_key(
            &self.descriptors,
            &probes,
            ReadBudget {
                budget: &budget,
                buffer_bytes: self.buffer_bytes,
                decode_headroom: self.buffer_bytes,
            },
            read_failed,
            |name, target| store_row(target, wanted.get(name) == Some(&true), &remaining, &budget),
            |_, entry| {
                rows.push(entry);
                Ok(())
            },
        )?;
        // ALLOC: at most one admitted handle per key in the descriptor round.
        let rows: BTreeMap<&str, Entry> = probes.into_iter().zip(rows).collect();
        selection.validate_literals(|name| {
            rows.get(name)
                .is_some_and(|entry| !matches!(entry, Entry::Missing))
        })?;

        // ALLOC: at most the admitted catalog and literal names, borrowed.
        let selected: Vec<&str> = selected
            .into_iter()
            .filter(|name| matches!(rows.get(*name), Some(Entry::Stream { .. })))
            .collect();
        if selected.is_empty() {
            return resp.send(200, JSON, EMPTY);
        }

        // The complete stream rows are admitted before the backing reads.
        let uuids = self.read_uuids(&rows, &budget, |bytes| body.reserve(bytes))?;
        let templates = if let Some(sets) = self.index.templates() {
            sets.inventory_names(&selected, body)?
        } else {
            Vec::new()
        };
        render::send(
            resp,
            selected.into_iter().filter_map(|name| {
                let Entry::Stream { row, .. } = rows.get(name)? else {
                    return None;
                };
                let template = templates
                    .iter()
                    .find(|(index, _)| index == name)
                    .map(|(_, template)| template.as_str());
                Some((row, template))
            }),
            &uuids,
        )
    }

    // Keep the error from the first absent name in the client's order.
    fn validate_prefix(&self, names: &[&str], budget: &MemoryBudget) -> Result<(), RestError> {
        visit_ordered(
            &self.descriptors,
            names,
            ReadBudget {
                budget,
                buffer_bytes: self.buffer_bytes,
                decode_headroom: self.buffer_bytes,
            },
            read_failed,
            |target| Ok(!matches!(target, Target::Absent)),
            |name, present| if present { Ok(()) } else { Err(missing(name)) },
        )
    }

    fn list_for(&self, selection: &Selection<'_>) -> Result<Vec<String>, RestError> {
        let Some(prefix) = selection.discovery_prefix() else {
            return Ok(Vec::new());
        };
        // LIST: one bounded raw page resolves wildcard names.
        match self.descriptors.names_in_raw_page(prefix, MAX_KEYS) {
            Ok(keys) => Ok(keys),
            Err(MetaError::InvalidName(_)) => Ok(Vec::new()),
            Err(MetaError::TooManyMatches { .. }) => Err(too_wide(
                "a data stream inventory can inspect at most 256 descriptor keys",
            )),
            Err(error) => Err(read_failed(error)),
        }
    }

    fn read_uuids<'a>(
        &self,
        rows: &'a BTreeMap<&str, Entry>,
        budget: &MemoryBudget,
        hold: impl FnOnce(usize) -> Result<(), RestError>,
    ) -> Result<BTreeMap<&'a str, Option<render::BackingUuid>>, RestError> {
        let members = || {
            rows.values().flat_map(|entry| {
                let indices = match entry {
                    Entry::Stream { row, .. } => row.indices.as_slice(),
                    _ => &[],
                };
                indices.iter().map(String::as_str)
            })
        };
        let members_count = members().count();
        // Reserve one B-tree node per possible name, including links and slack.
        let max_set_bytes = members_count.saturating_mul(256);
        let set_space = reserve(budget, max_set_bytes)?;
        // ALLOC: one borrowed key per unique backing entry, admitted above.
        let unique: BTreeSet<_> = members().collect();
        // A map node holds a bounded batch of key/value pairs. This reserves
        // for spare slots, links, the root node and the key and result vectors.
        let pair = size_of::<(&str, Option<render::BackingUuid>)>();
        let per_key = pair.saturating_mul(4).saturating_add(128);
        hold(unique.len().saturating_mul(per_key).saturating_add(4 << 10))?;
        // ALLOC: at most one reference per admitted backing entry.
        let names: Vec<_> = unique.into_iter().collect();
        drop(set_space);
        // ALLOC: one ordered result for each admitted backing-index lookup.
        let mut uuids = Vec::with_capacity(names.len());
        visit_ordered(
            &self.descriptors,
            &names,
            ReadBudget {
                budget,
                buffer_bytes: self.buffer_bytes,
                decode_headroom: self.buffer_bytes,
            },
            read_failed,
            |target| {
                let Target::Index(record) = target else {
                    return Ok(None);
                };
                let held = reserve(budget, record.uuid.len())?;
                // ALLOC: one bounded backing-index UUID, charged above.
                Ok(Some(render::BackingUuid::new(
                    record.uuid.into_owned(),
                    held,
                )))
            },
            |_, uuid| {
                uuids.push(uuid);
                Ok(())
            },
        )?;
        // ALLOC: at most one pair per admitted backing index.
        Ok(names.into_iter().zip(uuids).collect())
    }
}

fn store_row(
    target: Target<'_>,
    selected: bool,
    remaining: &AtomicUsize,
    budget: &MemoryBudget,
) -> Result<Entry, RestError> {
    match target {
        Target::Alias(alias) if alias.data_stream && selected => {
            remaining
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                    left.checked_sub(alias.indices.len())
                })
                .map_err(|_| {
                    too_wide("a data stream inventory can hold at most 1024 backing indices")
                })?;
            let size = render::Row::retained_bytes(&alias);
            let storage = reserve(budget, size)?;
            Ok(Entry::Stream {
                row: render::Row::own(alias),
                _storage: storage,
            })
        }
        Target::Absent => Ok(Entry::Missing),
        _ => Ok(Entry::Other),
    }
}
