//! Listings with values over the range map: the ranges a prefix overlaps,
//! walked in order, each page asked of its own group.

use oss_blob::error::{BlobError, BlobResult};
use oss_blob::store::{ListPage, MAX_LIST_KEYS};

use super::{ATTEMPTS, Groups, RangeStore};
use crate::command::{Query, Reply};
use crate::wire::Request;

/// One listed register: key, generation, value.
type Entry = (String, u64, Vec<u8>);

impl<G: Groups> RangeStore<G> {
    /// The registers with `prefix` after `start_after`, over every range
    /// the prefix overlaps, until the keys and values taken reach
    /// `max_bytes` or the page holds [`MAX_LIST_KEYS`]. A group whose
    /// bounds moved or that has a split pending is asked again after the
    /// map is read again, so a key outside a group's range or in its frozen
    /// half is never left out of a page that goes on past it.
    // LIST: a walk over the overlapping ranges in order, each read by
    // ReadIndex from its own group's memory; no store request. Linearizable
    // per range, not one snapshot across ranges (ADR 0906).
    pub(super) fn values(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_bytes: usize,
        visit: &mut dyn FnMut(&str, u64, &[u8]),
    ) -> BlobResult<ListPage> {
        'again: for _ in 0..ATTEMPTS {
            if self
                .map
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty()
            {
                self.reload()?;
            }
            // ALLOC: one entry a range, bounded by the map.
            let ranges: Vec<(String, u64)> = self
                .map
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .map(|(s, id)| (s.clone(), *id))
                .collect();
            // ALLOC: at most MAX_LIST_KEYS registers and max_bytes of keys
            // and values, plus one register a range.
            let mut out: Vec<Entry> = Vec::new();
            let (mut bytes, mut truncated) = (0_usize, false);
            let mut cursor = start_after.map(str::to_owned);
            for (i, (start, id)) in ranges.iter().enumerate() {
                let end = ranges.get(i.saturating_add(1)).map(|(s, _)| s.as_str());
                if end.is_some_and(|e| e <= prefix) {
                    continue;
                }
                if !prefix.is_empty() && start.as_str() > prefix && !start.starts_with(prefix) {
                    break;
                }
                if let (Some(e), Some(after)) = (end, cursor.as_deref())
                    && e <= after
                {
                    continue;
                }
                let budget = max_bytes.saturating_sub(bytes);
                if !out.is_empty() && (budget == 0 || out.len() >= MAX_LIST_KEYS) {
                    truncated = true;
                    break;
                }
                let page = Request::Query(Query::ListValues {
                    prefix: prefix.to_owned(),
                    start_after: cursor.clone(),
                    max_bytes: u64::try_from(budget).unwrap_or(u64::MAX),
                });
                match self.ask(*id, &page)? {
                    Reply::Values {
                        entries,
                        truncated: more,
                    } => {
                        // A group that shrank or froze answers with fewer
                        // registers and no error: confirm its bounds still
                        // match the map this walk used.
                        if !self.bounds_match(*id, end)? {
                            self.reload()?;
                            continue 'again;
                        }
                        if let Some((last, _, _)) = entries.last() {
                            cursor = Some(last.clone());
                        }
                        for (k, _, v) in &entries {
                            bytes = bytes.saturating_add(k.len()).saturating_add(v.len());
                        }
                        out.extend(entries);
                        if out.len() > MAX_LIST_KEYS {
                            out.truncate(MAX_LIST_KEYS);
                            truncated = true;
                            break;
                        }
                        if more {
                            truncated = true;
                            break;
                        }
                    }
                    Reply::WrongRange { .. } | Reply::Moving { .. } => {
                        self.reload()?;
                        continue 'again;
                    }
                    _ => return Err(BlobError::Unavailable),
                }
            }
            for (k, generation, value) in &out {
                visit(k, *generation, value);
            }
            return Ok(ListPage {
                keys: out.len(),
                truncated,
            });
        }
        Err(BlobError::Unavailable)
    }
}
