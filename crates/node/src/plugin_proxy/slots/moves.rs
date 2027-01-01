//! `GET /_serverless/slot_moves/_names`: an administrator's page through
//! the catalog names this cluster holds in slots its map moves to another
//! cluster, or that cluster owns, the candidates a move resolves and,
//! once it ended, retires. A call makes one LIST of at
//! most [`MAX_LIST_KEYS`] catalog names, placed by the map in memory, and
//! reads the register of each name in the span to answer its kind (an
//! index, an alias, a data stream, or gone) and the first names outside
//! the span it reaches: an alias's members, the aliases naming an index
//! ([`move_kinds`]). A moving slot takes no creates, so the
//! list is final once every node of this cluster has read the moving
//! epoch; a move lists again after its seal. `lo` and `hi` keep the page to
//! the names whose slot is within them, so one move's tool sees only its
//! own span's names when several spans move to one target.

use std::io::Write as _;
use std::sync::Arc;

use oss_blob::MAX_LIST_KEYS;
use oss_meta::{DescriptorStore, MAX_NAME_BYTES, MetaError};
use oss_rest::{
    Exception, JSON, Method, Request, Response, RestError, RouteError, Router, write_json_str,
};

use super::move_kinds::{self, READERS, RECORD_BYTES, SHOWN};
use crate::route_util::read_body;
use crate::settings::clusters_live::{LiveClusters, Mapped, is_local};
use oss_doc::mapping::json::{Json, parse};

/// The query parameters a page takes.
const PARAMS: &[&str] = &["target", "after", "lo", "hi", "epoch"];
/// The query parameters a `_kinds` call takes.
const KINDS_PARAMS: &[&str] = &["target", "lo", "hi", "epoch"];

/// What a page holds at most: the raw names one LIST answers, the names
/// outside the span each shows, and all of them escaped into the answer, at
/// most six bytes a byte, with room for each key's prefix and the framing;
/// and the buffers of the readers of the names' kinds.
const ANSWER_BYTES: usize =
    MAX_LIST_KEYS * ((1 + SHOWN) * MAX_NAME_BYTES * 7 + 256) + READERS * RECORD_BYTES;

/// What a call asks about: the map, the target and the span.
type Asked = (Arc<Mapped>, String, (u16, u16));

/// The names a source pages through, over the map it follows.
struct Names {
    live: Arc<LiveClusters>,
    descriptors: DescriptorStore,
}

impl Names {
    /// The map and span a call asks about, after its checks: `target` moves
    /// or owns slots of this cluster, and this node's map is at least at the
    /// caller's `epoch` (else 409 before anything is read).
    fn asked(&self, req: &Request<'_>) -> Result<Asked, RestError> {
        let target = req.param("target").ok_or_else(|| {
            RestError::illegal_argument("[target] names the cluster slots move to")
        })?;
        oss_format::check_cluster_id(&target)
            .map_err(|e| RestError::illegal_argument(format!("[target]: {e}")))?;
        let span = span(req)?;
        let wanted = epoch(req)?;
        let mapped = match self.live.routing() {
            Some(Ok(mapped)) => mapped,
            Some(Err(why)) => return Err(unavailable(&why)),
            None => return Err(no_move(&target)),
        };
        if !moves_to(&mapped, &target) && !owns(&mapped, &target) {
            return Err(no_move(&target));
        }
        if mapped.map().epoch() < wanted {
            return Err(behind(mapped.map().epoch(), wanted));
        }
        Ok((mapped, target.into_owned(), span))
    }

    fn page(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let after = req.param("after").map(|a| a.into_owned());
        if after.as_ref().is_some_and(|a| a.len() > MAX_NAME_BYTES) {
            return Err(RestError::illegal_argument(format!(
                "[after] is a catalog name of at most {MAX_NAME_BYTES} bytes"
            )));
        }
        let (mapped, target, span) = self.asked(req)?;
        req.body().reserve(ANSWER_BYTES)?;
        let (names, next, inspected) = self
            .descriptors
            .raw_names_after("", after.as_deref(), MAX_LIST_KEYS)
            .map_err(|e| match e {
                MetaError::InvalidArgument(_) | MetaError::InvalidName(_) => {
                    RestError::illegal_argument(e.to_string())
                }
                _ => unavailable(&e.to_string()),
            })?;
        // ALLOC: at most MAX_LIST_KEYS borrowed names.
        let moving: Vec<&str> = names
            .iter()
            .map(String::as_str)
            .filter(|name| placed_at(&mapped, name, &target) && in_span(&mapped, name, span))
            .collect();
        let mut out = self.entries(&mapped, &moving, span)?;
        out.extend_from_slice(b",\"next\":");
        match next {
            Some(next) => write_json_str(&mut out, &next)?,
            None => out.extend_from_slice(b"null"),
        }
        write!(out, ",\"inspected\":{inspected}}}")?;
        resp.send(200, JSON, &out)
    }

    /// `POST /_serverless/slot_moves/_names/_kinds`: the same entries for
    /// names the caller already knows, `{"names":[...]}`, at most one page,
    /// each placed as a page's are; no LIST (AC-48).
    fn kinds(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let (mapped, target, span) = self.asked(req)?;
        // The body, its parsed tree and the names kept, then the answer.
        req.body()
            .reserve(ANSWER_BYTES.saturating_add(BODY_BYTES.saturating_mul(3)))?;
        let body = read_body(req, BODY_BYTES, "the names are more than one page")?;
        let names = names_of(&body)?;
        if let Some(stray) = names
            .iter()
            .find(|name| !placed_at(&mapped, name, &target) || !in_span(&mapped, name, span))
        {
            return Err(RestError::illegal_argument(format!(
                "[{stray}] is not in the slots this cluster moves to [{target}] within [lo]-[hi]"
            )));
        }
        // ALLOC: at most MAX_LIST_KEYS borrowed names.
        let known: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut out = self.entries(&mapped, &known, span)?;
        out.push(b'}');
        resp.send(200, JSON, &out)
    }

    /// `{"epoch":..,"names":[..]` for `names`, each with its kind read.
    fn entries(
        &self,
        mapped: &Mapped,
        names: &[&str],
        span: (u16, u16),
    ) -> Result<Vec<u8>, RestError> {
        let inside = |name: &str| in_span(mapped, name, span);
        let kinds =
            move_kinds::kinds(&self.descriptors, names, &inside).map_err(|e| unavailable(&e))?;
        // ALLOC: the answer, within ANSWER_BYTES reserved by the caller.
        let mut out: Vec<u8> = Vec::with_capacity(64);
        write!(out, "{{\"epoch\":{},\"names\":[", mapped.map().epoch())?;
        for (at, (name, kind)) in names.iter().zip(&kinds).enumerate() {
            if at > 0 {
                out.push(b',');
            }
            out.extend_from_slice(b"{\"name\":");
            write_json_str(&mut out, name)?;
            write!(out, ",\"kind\":\"{}\",\"outside\":[", kind.word())?;
            for (at, other) in kind.outside().iter().enumerate() {
                if at > 0 {
                    out.push(b',');
                }
                write_json_str(&mut out, other)?;
            }
            out.extend_from_slice(b"]}");
        }
        out.push(b']');
        Ok(out)
    }
}

/// The most bytes of a `_kinds` body: a page of names, each JSON-escaped.
const BODY_BYTES: usize = MAX_LIST_KEYS * (MAX_NAME_BYTES * 6 + 3) + 64;

/// The names of a `_kinds` body: 1 to a page of them.
fn names_of(body: &[u8]) -> Result<Vec<String>, RestError> {
    let doc = parse(body).map_err(|e| RestError::illegal_argument(e.reason))?;
    let Some(Json::Arr(items)) = doc.get("names") else {
        return Err(RestError::illegal_argument("the body is {\"names\":[...]}"));
    };
    if items.is_empty() || items.len() > MAX_LIST_KEYS {
        return Err(RestError::illegal_argument(format!(
            "a call names 1 to {MAX_LIST_KEYS} names"
        )));
    }
    items
        .iter()
        .map(|item| match item {
            Json::Str(name) if !name.is_empty() && name.len() <= MAX_NAME_BYTES => Ok(name.clone()),
            _ => Err(RestError::illegal_argument(
                "a name is a string of 1 to 255 bytes",
            )),
        })
        // ALLOC: at most MAX_LIST_KEYS names, within BODY_BYTES reserved.
        .collect()
}

/// Whether `mapped` moves any slot from this cluster to `target`.
fn moves_to(mapped: &Mapped, target: &str) -> bool {
    (0..oss_format::SLOTS).any(|slot| {
        mapped
            .map()
            .place(slot)
            .is_some_and(|at| at.owner == mapped.this() && at.target == Some(target))
    })
}

/// Whether `target`, another cluster, owns any slot in `mapped`.
fn owns(mapped: &Mapped, target: &str) -> bool {
    target != mapped.this()
        && (0..oss_format::SLOTS).any(|slot| {
            mapped
                .map()
                .place(slot)
                .is_some_and(|at| at.owner == target)
        })
}

/// Whether `name`, held here, moves to `target` or `target` owns its slot:
/// a move's candidate, or once it ended a copy to retire.
fn placed_at(mapped: &Mapped, name: &str, target: &str) -> bool {
    if is_local(name) || target == mapped.this() {
        return false;
    }
    let at = mapped.map().place_name(name);
    moving_to(mapped, name, target) || (at.owner == target && at.target != Some(mapped.this()))
}

/// The slots `lo` to `hi` the caller asks about, every slot unless given.
fn span(req: &Request<'_>) -> Result<(u16, u16), RestError> {
    let slot = |key: &str, default: u16| -> Result<u16, RestError> {
        match req.param(key) {
            None => Ok(default),
            Some(text) => text
                .parse::<u16>()
                .ok()
                .filter(|slot| *slot < oss_format::SLOTS)
                .ok_or_else(|| {
                    RestError::illegal_argument(format!(
                        "[{key}] is a slot below {}",
                        oss_format::SLOTS
                    ))
                }),
        }
    };
    let (lo, hi) = (slot("lo", 0)?, slot("hi", oss_format::SLOTS - 1)?);
    if lo > hi {
        return Err(RestError::illegal_argument("[lo] is at most [hi]"));
    }
    Ok((lo, hi))
}

/// The epoch the caller asks a page at, 0 unless given.
fn epoch(req: &Request<'_>) -> Result<u64, RestError> {
    req.param("epoch").map_or(Ok(0), |text| {
        text.parse::<u64>()
            .map_err(|_| RestError::illegal_argument("[epoch] is a map epoch"))
    })
}

/// 409: this node's map is at `at`, before the `wanted` epoch.
fn behind(at: u64, wanted: u64) -> RestError {
    RestError::exception(
        409,
        // ALLOC: error path; one message.
        Exception::new(
            "serverless_slot_move_exception",
            format!("this node's map is at epoch {at}, before {wanted}: ask again"),
        ),
    )
}

/// Whether `name`'s slot is within `span`.
fn in_span(mapped: &Mapped, name: &str, (lo, hi): (u16, u16)) -> bool {
    let map = mapped.map();
    let slot = oss_format::slot_of(oss_format::tenant_key(name, map.separator()));
    (lo..=hi).contains(&slot)
}

/// Whether `name` is this cluster's and its slot moves to `target`.
fn moving_to(mapped: &Mapped, name: &str, target: &str) -> bool {
    if is_local(name) {
        return false;
    }
    let at = mapped.map().place_name(name);
    at.owner == mapped.this() && at.target == Some(target)
}

fn no_move(target: &str) -> RestError {
    RestError::exception(
        409,
        Exception::new(
            "serverless_slot_move_exception",
            // ALLOC: error path; one message.
            format!("this cluster's slot map moves no slot of its own to [{target}]"),
        ),
    )
}

fn unavailable(why: &str) -> RestError {
    RestError::exception(
        503,
        Exception::new(
            "serverless_slot_unavailable_exception",
            // ALLOC: error path; one message.
            format!("the names are not listed now ({why}); retry"),
        ),
    )
}

/// `router` with the listing over the map `live` follows and the catalog
/// `descriptors` holds.
///
/// # Errors
///
/// The route is already registered.
pub(crate) fn mount(
    router: Router,
    live: &Arc<LiveClusters>,
    descriptors: DescriptorStore,
) -> Result<Router, RouteError> {
    // ALLOC: once a node.
    let names = Arc::new(Names {
        live: Arc::clone(live),
        descriptors,
    });
    let kinds = Arc::clone(&names);
    router
        .route(
            Method::Get,
            "/_serverless/slot_moves/_names",
            PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| names.page(req, resp),
        )?
        .route(
            Method::Post,
            "/_serverless/slot_moves/_names/_kinds",
            KINDS_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| kinds.kinds(req, resp),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    use oss_format::{ORIGINS_KEY, SELF_KEY, SLOTS_KEY};

    fn mapped(slots: &str) -> Arc<Mapped> {
        let live = LiveClusters::default();
        let held: &[(&str, &str)] = &[
            (SLOTS_KEY, slots),
            (SELF_KEY, "a"),
            (ORIGINS_KEY, "a=http://h:1,b=http://h:2,c=http://h:3"),
        ];
        live.apply(&held);
        match live.routing() {
            Some(Ok(mapped)) => mapped,
            _ => panic!("the map reads"),
        }
    }

    // tenant-42 -> 3554, globex -> 12846.
    #[test]
    fn only_this_clusters_names_moving_to_the_target_are_listed() {
        let map = mapped("4;_;0-5000=a>b!;5001-8000=a;8001-16383=c>a");
        assert!(moves_to(&map, "b"));
        assert!(!moves_to(&map, "a"));
        assert!(!moves_to(&map, "c"));
        assert!(moving_to(&map, "tenant-42_x", "b"));
        assert!(moving_to(&map, ".ds-tenant-42_s-000001", "b"));
        assert!(!moving_to(&map, "tenant-42_x", "c"));
        // Another cluster's moving slot, and the cluster's own names.
        assert!(!moving_to(&map, "globex_x", "a"));
        assert!(!moving_to(&map, ".plugins-ml-config", "b"));
    }

    #[test]
    fn once_a_move_ended_the_names_held_in_the_targets_slots_are_listed() {
        let map = mapped("5;_;0-5000=b@1;5001-8000=a;8001-16383=c>a");
        assert!(!moves_to(&map, "b"));
        assert!(owns(&map, "b") && owns(&map, "c"));
        assert!(!owns(&map, "a"));
        assert!(placed_at(&map, "tenant-42_x", "b"));
        assert!(!placed_at(&map, "tenant-42_x", "c"));
        assert!(!placed_at(&map, "tenant-42_x", "a"));
        assert!(!placed_at(&map, ".plugins-ml-config", "b"));
        // A slot moving here holds the target's copy, not a leftover.
        assert!(!placed_at(&map, "globex_x", "c"));
    }
}
