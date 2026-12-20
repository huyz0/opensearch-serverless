//! The `StateStore` face of the range store: reads, writes and listings
//! routed over the range map (ADR 0906).

use oss_blob::error::{BlobError, BlobResult};
use oss_blob::register::{RegisterRead, SwapOutcome};
use oss_blob::state::{StateStore, Watched};
use oss_blob::store::ListPage;

use super::{ATTEMPTS, Groups, MAP_PREFIX, RangeStore};
use crate::command::{Op, Query, Reply};
use crate::store::{watch_request, watched};
use crate::wire::Request;

/// The most tokens a store keeps with the group that gave them; past it
/// every chain starts again from a head (`TooOld`).
const WATCHED_TOKENS: usize = 1_024;

impl<G: Groups> StateStore for RangeStore<G> {
    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        let get = Request::Query(Query::Get {
            key: key.to_owned(),
        });
        match self.routed(key, &get)? {
            Reply::Value(None) => Ok(None),
            Reply::Value(Some((generation, value))) => {
                let Some(front) = buf.get_mut(..value.len()) else {
                    return Err(BlobError::InvalidArgument(
                        "register does not fit the buffer",
                    ));
                };
                front.copy_from_slice(&value);
                Ok(Some(RegisterRead {
                    generation,
                    len: value.len(),
                }))
            }
            _ => Err(BlobError::Unavailable),
        }
    }

    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        let op = Op::Swap {
            key: key.to_owned(),
            expected,
            value: value.to_vec(),
            rand: self.groups.draw().ok_or(BlobError::Unavailable)?,
        };
        match self.routed(key, &Request::Op(op))? {
            Reply::Swap(o) => Ok(o),
            _ => Err(BlobError::Unavailable),
        }
    }

    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        let op = Op::Create {
            key: key.to_owned(),
            value: value.to_vec(),
            rand: self.groups.draw().ok_or(BlobError::Unavailable)?,
        };
        match self.routed(key, &Request::Op(op))? {
            Reply::Swap(o) => Ok(o),
            _ => Err(BlobError::Unavailable),
        }
    }

    // LIST: a walk over the overlapping ranges; no store request.
    fn list_values(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_bytes: usize,
        visit: &mut dyn FnMut(&str, u64, &[u8]),
    ) -> BlobResult<Option<ListPage>> {
        self.values(prefix, start_after, max_bytes, visit).map(Some)
    }

    /// Watches `prefix` on the group whose range holds it. A token is an
    /// apply index of the group that gave it, so every token handed out is
    /// kept with its group, and a token goes back only to that group: one
    /// not kept (never given, already used, forgotten), given by two groups,
    /// or routed to another group (the map moved the prefix) is answered
    /// `TooOld`, and the watcher starts again from a head. A group that no
    /// longer holds the prefix answers `TooOld` or `WrongRange` itself; the
    /// map is read again then, so the next head goes where the prefix is.
    fn watch(
        &self,
        prefix: &str,
        after: Option<u64>,
        max: usize,
        hold: std::time::Duration,
    ) -> BlobResult<Option<Watched>> {
        if prefix.starts_with(MAP_PREFIX) {
            return Err(BlobError::InvalidArgument("a key under the map's prefix"));
        }
        let id = self.route(prefix)?;
        let lock = || {
            self.watching
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        if let Some(token) = after {
            // ALLOC: one key a continued call.
            let given = lock().remove(&(prefix.to_owned(), token));
            if given != Some(Some(id)) {
                return Ok(Some(Watched::TooOld));
            }
        }
        let reply = self.ask(id, &watch_request(prefix, after, max, hold))?;
        if matches!(
            reply,
            Reply::WrongRange { .. } | Reply::Moving { .. } | Reply::TooOld
        ) {
            self.reload()?;
            return Ok(Some(Watched::TooOld));
        }
        let answer = watched(reply)?;
        if let Some(Watched::Changes { token, .. }) = &answer {
            let mut given = lock();
            if given.len() >= WATCHED_TOKENS {
                // Every chain starts again from a head: safe, and rare.
                given.clear();
            }
            // ALLOC: one entry a token handed out, at most WATCHED_TOKENS.
            let entry = given.entry((prefix.to_owned(), *token)).or_insert(Some(id));
            if *entry != Some(id) {
                // Two groups gave the same token: it is no one's.
                *entry = None;
            }
        }
        Ok(answer)
    }

    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool> {
        let op = Op::Delete {
            key: key.to_owned(),
            expected,
        };
        match self.routed(key, &Request::Op(op))? {
            Reply::Deleted(applied) => Ok(applied),
            _ => Err(BlobError::Unavailable),
        }
    }

    // LIST: a walk over the overlapping ranges in order, each one read by
    // ReadIndex from its own group's memory; no store request. Linearizable
    // per range, not one snapshot across ranges (ADR 0906).
    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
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
            let ranges: Vec<(String, u64)> = self
                .map
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .map(|(s, id)| (s.clone(), *id))
                .collect();
            let mut out: Vec<(String, u64)> = Vec::new();
            let mut truncated = false;
            let mut cursor = start_after.map(str::to_owned);
            for (i, (start, id)) in ranges.iter().enumerate() {
                let end = ranges.get(i.saturating_add(1)).map(|(s, _)| s.as_str());
                // Ranges wholly before the prefix or after the cursor's
                // reach hold nothing to list.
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
                let want = max_keys.saturating_sub(out.len());
                if want == 0 {
                    truncated = true;
                    break;
                }
                let page = Request::Query(Query::List {
                    prefix: prefix.to_owned(),
                    start_after: cursor.clone(),
                    max: want,
                });
                match self.ask(*id, &page)? {
                    Reply::Page {
                        keys,
                        truncated: more,
                    } => {
                        // A group that shrank or froze answers a listing with
                        // fewer keys and no error: confirm its bounds still
                        // match the map this walk used.
                        if !self.bounds_match(*id, end)? {
                            self.reload()?;
                            continue 'again;
                        }
                        if let Some((last, _)) = keys.last() {
                            cursor = Some(last.clone());
                        }
                        out.extend(keys);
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
            for (k, len) in &out {
                visit(k, *len);
            }
            return Ok(ListPage {
                keys: out.len(),
                truncated,
            });
        }
        Err(BlobError::Unavailable)
    }
}
