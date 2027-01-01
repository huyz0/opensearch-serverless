//! The names a slot move sealed (`docs/specs/serverless-clusters` AC-42):
//! `POST /_serverless/slot_moves/_record/_names?id=&run=&part=[&last=true]`
//! posts one part of them, and the automatic retire reads the parts instead
//! of paging the whole catalog.
//!
//! Cost: a part is one GET of the open register and one conditional create
//! of `<base>slot-moves/<id>/names-<part>` (a GET more when it is there
//! already); the last part is one GET and conditional PUT of the open
//! register more, recording the list. At most [`PART_NAMES`] names a part,
//! so a move of `n` names writes `n / 1,000` parts and one register swap;
//! the retire then reads one GET a part where it made one LIST a page of
//! the whole catalog. A part missing at the retire makes it walk the
//! catalog instead, from its start.

use oss_blob::MAX_LIST_KEYS;
use oss_blob::register::SwapOutcome;
use oss_doc::mapping::json::{Json, parse};
use oss_mem::Pool;
use oss_meta::MAX_NAME_BYTES;
use oss_rest::{JSON, Request, Response, RestError};

use super::move_record::{Entry, Manifest, Step};
use super::move_record_route::store_failed;
use super::retire_pass::in_span;
use super::{ReplicationService, refuse};
use crate::route_util::read_body;

/// The most names a part holds: one catalog page's worth.
pub(super) const PART_NAMES: usize = MAX_LIST_KEYS;
/// The most bytes a part holds as stored, a name and its newline each.
pub(super) const PART_BYTES: usize = PART_NAMES * (MAX_NAME_BYTES + 1);
/// The most bytes of a part's body as posted: each name JSON-escaped.
const BODY_BYTES: usize = PART_NAMES * (MAX_NAME_BYTES * 6 + 3) + 64;
/// What a post holds beside its body (which `read_body` reserves): the
/// parsed tree, at most the body again, then the names kept, joined, and a
/// part read back with its names, a `String`'s bookkeeping on each.
const POST_BYTES: usize = BODY_BYTES + 4 * PART_BYTES + 2 * PART_NAMES * 24;
/// How a retire cursor names a part, which no index name starts with.
const PART_CURSOR: &str = "part:";

fn move_refused(reason: String) -> RestError {
    refuse(409, "serverless_slot_move_exception", reason)
}

/// Where the move's part `part` lives.
fn part_key(base: &str, id: &str, part: u32) -> String {
    // ALLOC: one key a call.
    format!("{base}slot-moves/{id}/names-{part}")
}

/// The names `body` posts: `{"names":[...]}`, at most [`PART_NAMES`].
fn names_of(body: &[u8]) -> Result<Vec<String>, RestError> {
    let doc = parse(body).map_err(|e| RestError::illegal_argument(e.reason))?;
    let Some(Json::Arr(items)) = doc.get("names") else {
        return Err(RestError::illegal_argument("the body is {\"names\":[...]}"));
    };
    if items.is_empty() || items.len() > PART_NAMES {
        return Err(RestError::illegal_argument(format!(
            "a part holds 1 to {PART_NAMES} names"
        )));
    }
    items
        .iter()
        .map(|item| match item {
            Json::Str(name)
                if !name.is_empty() && name.len() <= MAX_NAME_BYTES && !name.contains('\n') =>
            {
                Ok(name.clone())
            }
            _ => Err(RestError::illegal_argument(
                "a name is a string of 1 to 255 bytes",
            )),
        })
        // ALLOC: at most PART_NAMES names of MAX_NAME_BYTES, within POST_BYTES.
        .collect()
}

/// Whether `run` may post part `part` of move `entry` (`last` closing the
/// list): the list as it stands after it. Parts before the last are not
/// recorded, so their order is not judged; a part the last one counts and
/// the retire finds missing makes it walk the catalog.
pub(super) fn may_post(
    entry: &Entry,
    run: &str,
    part: u32,
    last: bool,
) -> Result<Manifest, String> {
    if entry.run != run {
        // ALLOC: error path; one message.
        return Err(format!(
            "slot move [{}] is driven by run [{}]",
            entry.id(),
            entry.run
        ));
    }
    if entry.step != Step::Frozen {
        // ALLOC: error path; one message.
        return Err(format!(
            "slot move [{}] is {}; its names are posted while it is frozen",
            entry.id(),
            entry.step.name()
        ));
    }
    let Manifest { parts, done } = entry.names;
    let closing = Manifest {
        parts: part.saturating_add(1),
        done: true,
    };
    if !done {
        return Ok(if last { closing } else { entry.names });
    }
    // The list is closed: only its last part, asked again, is answered.
    if last && closing.parts == parts {
        return Ok(entry.names);
    }
    // ALLOC: error path; one message.
    Err(format!(
        "slot move [{}] posted its last names at part {}",
        entry.id(),
        parts.saturating_sub(1)
    ))
}

/// The part a retire `cursor` names, when the list is `done`: the first at
/// none, a part by [`PART_CURSOR`]; `None` for a catalog cursor.
pub(super) fn part_of(cursor: Option<&str>) -> Option<u32> {
    match cursor {
        None => Some(0),
        Some(c) => c.strip_prefix(PART_CURSOR)?.parse().ok(),
    }
}

impl ReplicationService {
    /// `POST /_serverless/slot_moves/_record/_names?id=&run=&part=[&last=true]`.
    pub(super) fn post_names(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let param = |key: &str| {
            req.param(key)
                .map(|v| v.into_owned())
                // ALLOC: error path; one message.
                .ok_or_else(|| RestError::illegal_argument(format!("[{key}] is required")))
        };
        let (id, run) = (param("id")?, param("run")?);
        let part = param("part")?
            .parse::<u32>()
            .map_err(|_| RestError::illegal_argument("[part] is a whole number"))?;
        let last = match req.param("last").as_deref() {
            None | Some("false") => false,
            Some("true") => true,
            Some(_) => return Err(RestError::illegal_argument("[last] is true or false")),
        };
        let reserved = self
            .budget
            .try_reserve(Pool::RequestBodies, POST_BYTES)
            .map_err(|e| refuse(429, "rejected_execution_exception", e.to_string()))?;
        let body = read_body(req, BODY_BYTES, "a part of names is larger than it may be")?;
        let names = names_of(&body)?;
        let mapped = self.mapped_for_names()?;
        let (open, _) = self.read_open()?;
        let entry = open.iter().find(|e| e.id() == id).ok_or_else(|| {
            refuse(
                404,
                "resource_not_found_exception",
                format!("no slot move [{id}] is open from this cluster"),
            )
        })?;
        may_post(entry, &run, part, last).map_err(move_refused)?;
        if let Some(stray) = names
            .iter()
            .find(|n| !in_span(&mapped, n, (entry.lo, entry.hi)))
        {
            return Err(RestError::illegal_argument(format!(
                "[{stray}] is not in slots {}-{} of this move",
                entry.lo, entry.hi
            )));
        }
        let text = names.join("\n");
        let key = part_key(&self.base, &id, part);
        let outcome = self
            .store
            .create_register(&key, text.as_bytes())
            .map_err(store_failed)?;
        if !matches!(outcome, SwapOutcome::Applied(_))
            && self.read_part(&id, part)?.as_ref() != Some(&names)
        {
            return Err(move_refused(format!(
                "part {part} of slot move [{id}] holds other names"
            )));
        }
        let entry = if last {
            self.change_open(|open| {
                let Some(entry) = open.iter_mut().find(|e| e.id() == id) else {
                    return Err(refuse(
                        404,
                        "resource_not_found_exception",
                        format!("no slot move [{id}] is open from this cluster"),
                    ));
                };
                entry.names = may_post(entry, &run, part, last).map_err(move_refused)?;
                Ok(entry.clone())
            })?
        } else {
            entry.clone()
        };
        drop(reserved);
        resp.send(200, JSON, entry.to_json().as_bytes())
    }

    /// The map, as the names route needs it: 409 without one.
    fn mapped_for_names(
        &self,
    ) -> Result<std::sync::Arc<crate::settings::clusters_live::Mapped>, RestError> {
        match self.live.routing() {
            None => Err(move_refused("this cluster has no slot map".to_owned())),
            Some(Err(why)) => Err(store_failed(why)),
            Some(Ok(mapped)) => Ok(mapped),
        }
    }

    /// Part `part` of move `id`'s names: one GET; none when it is missing.
    fn read_part(&self, id: &str, part: u32) -> Result<Option<Vec<String>>, RestError> {
        // ALLOC: one part's bytes, PART_BYTES, within the caller's reservation.
        let mut buf = vec![0u8; PART_BYTES];
        let Some(read) = self
            .store
            .read_register(&part_key(&self.base, id, part), &mut buf)
            .map_err(store_failed)?
        else {
            return Ok(None);
        };
        let text = std::str::from_utf8(buf.get(..read.len).unwrap_or_default())
            .map_err(|_| store_failed("a part of a move's names is not text"))?;
        // ALLOC: at most PART_NAMES names, within the part read.
        Ok(Some(
            text.split('\n')
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
                .collect(),
        ))
    }

    /// The retire's next page of names after `cursor`: a part of the names
    /// its run posted, when that list is done and the cursor is a part's;
    /// else one LIST of the catalog. A part missing, or a part's cursor with
    /// no list (dropped by an older build), starts the walk over from the
    /// catalog's start, said by [`Page::restarted`].
    pub(super) fn retire_page(&self, entry: &Entry, cursor: Option<&str>) -> Result<Page, String> {
        let Manifest { parts, done } = entry.names;
        let mut cursor = cursor;
        let mut restarted = false;
        match (done, part_of(cursor)) {
            (true, Some(part)) if part >= parts => {
                return Ok(Page::default());
            }
            (true, Some(part)) => {
                let id = entry.id();
                if let Some(names) = self.read_part(&id, part).map_err(|e| format!("{e:?}"))? {
                    let next = part.saturating_add(1);
                    // ALLOC: one cursor a part.
                    let next = (next < parts).then(|| format!("{PART_CURSOR}{next}"));
                    return Ok(Page {
                        names,
                        next,
                        restarted,
                    });
                }
                oss_obs::info!(
                    "a slot move's posted names are missing a part: walking the catalog",
                    move_id = id.as_str(),
                    part = part
                );
                (cursor, restarted) = (None, true);
            }
            _ if cursor.is_some_and(|c| c.starts_with(PART_CURSOR)) => {
                oss_obs::info!(
                    "a slot move's retire stood at a part of a list no longer held: walking the catalog",
                    move_id = entry.id().as_str()
                );
                (cursor, restarted) = (None, true);
            }
            _ => {}
        }
        // LIST: one page of the catalog's names, from the record's cursor.
        let (names, next, _) = self
            .descriptors
            .raw_names_after("", cursor, MAX_LIST_KEYS)
            .map_err(|e| e.to_string())?;
        Ok(Page {
            names,
            next,
            restarted,
        })
    }
}

/// A page of names for the retire.
#[derive(Debug, Default)]
pub(super) struct Page {
    /// The names, raw: the retire places and judges each.
    pub(super) names: Vec<String>,
    /// The cursor after them; none at the end.
    pub(super) next: Option<String>,
    /// The walk started over from the catalog's start: what it counted as
    /// left before is counted again.
    pub(super) restarted: bool,
}

#[cfg(test)]
#[path = "move_names_tests.rs"]
mod tests;
