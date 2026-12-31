//! `POST /_serverless/slot_moves/_retire?index=<name>`: the source's retire
//! of its copy of an index a move sealed and ended at another cluster
//! (`docs/specs/serverless-clusters` AC-37), on a route no slot divert
//! places, as the seal is.
//!
//! The copy is deleted only when, as this node's map reads, another cluster
//! owns the name's slot and the slot's gained time is at least
//! [`LiveClusters::retire_hold_ms`] ago, and the index's own record holds
//! the slot seal: the one delete the seal and the change check let pass. A
//! name whose slot this cluster owns, moving or not, is refused 409; so is
//! one held before the hold ends, its reason naming when it ends. A slot
//! whose gained time the map no longer gives is past any hold. An index
//! that is not sealed is never retired: a name another cluster owns that
//! this one holds unsealed did not come from a move and is left for an
//! administrator.
//!
//! Cost: the delete's own (a descriptor read, the heads' reads, the intent
//! and the purge), nothing when refused by the map; a sealed refusal reads
//! the descriptor once.

use oss_rest::{JSON, Request, Response, RestError};

use super::moving::named;
use super::{ReplicationService, refuse};
use crate::settings::clusters_live::{LiveClusters, Mapped, is_local};

/// What the map says of a retire of a name.
#[derive(Debug, PartialEq, Eq)]
enum Due {
    /// Another cluster owns the slot and the hold passed.
    Now,
    /// Another cluster owns the slot; the hold ends at this time.
    At(u64),
    /// This cluster owns the slot: nothing moved away.
    Owned,
}

/// Whether `name`, held here, may be retired at `now_ms` under `mapped`
/// and a hold of `hold_ms`.
fn due(mapped: &Mapped, name: &str, now_ms: u64, hold_ms: u64) -> Due {
    let at = mapped.map().place_name(name);
    if at.owner == mapped.this() {
        return Due::Owned;
    }
    match at.gained_ms.map(|gained| gained.saturating_add(hold_ms)) {
        Some(end) if end > now_ms => Due::At(end),
        _ => Due::Now,
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

impl ReplicationService {
    /// `POST /_serverless/slot_moves/_retire`.
    pub(super) fn retire(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let index = named(req)?;
        check_due(&self.live, &index, now_ms())?;
        req.body().reserve(self.deletes.remove_bytes())?;
        let retired = self.deletes.retire(&index);
        req.body().release(self.deletes.remove_bytes());
        let retired = retired.map_err(|e| {
            crate::route_util::meta_failed(&e, 503, "serverless_slot_unavailable_exception")
        })?;
        let body: &[u8] = if retired {
            br#"{"retired":true}"#
        } else {
            br#"{"retired":false}"#
        };
        resp.send(200, JSON, body)
    }
}

/// Refuses a retire of `index` at `now_ms` unless `live`'s map lets it.
fn check_due(live: &LiveClusters, index: &str, now_ms: u64) -> Result<(), RestError> {
    if is_local(index) {
        return Err(move_refusal(format!(
            "[{index}] is this cluster's own and never moves"
        )));
    }
    let mapped = match live.routing() {
        Some(Ok(mapped)) => mapped,
        Some(Err(why)) => {
            return Err(refuse(
                503,
                "serverless_slot_unavailable_exception",
                // ALLOC: error path; one message.
                format!("the slot map this node read does not read ({why}); retry"),
            ));
        }
        None => {
            return Err(move_refusal(format!(
                "no slot map is set, so [{index}] moved nowhere"
            )));
        }
    };
    match due(&mapped, index, now_ms, live.retire_hold_ms()) {
        Due::Now => Ok(()),
        Due::At(end) => Err(move_refusal(format!(
            "[{index}] moved away; its copy here is retired from [{end}] ms"
        ))),
        Due::Owned => Err(move_refusal(format!(
            "this cluster owns the slot of [{index}]; a copy is retired once a move ended elsewhere"
        ))),
    }
}

fn move_refusal(reason: String) -> RestError {
    refuse(409, "serverless_slot_move_exception", reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Arc;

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
            other => panic!("the map reads: {other:?}"),
        }
    }

    #[test]
    fn a_name_is_retired_only_once_another_cluster_owns_it_past_the_hold() {
        let slot = oss_format::slot_of(oss_format::tenant_key("tenant-42_x", "_"));
        let others = |owner: &str, tail: &str| {
            format!(
                "3;_;0-{}=a;{slot}-{slot}={owner}{tail};{}-16383=a",
                slot - 1,
                slot + 1
            )
        };
        let gone = mapped(&others("b", "@1000"));
        assert_eq!(due(&gone, "tenant-42_x", 1_999, 1_000), Due::At(2_000));
        assert_eq!(due(&gone, "tenant-42_x", 2_000, 1_000), Due::Now);
        assert_eq!(due(&gone, "globex_x", 9_999, 1_000), Due::Owned);
        let unstamped = mapped(&others("b", ""));
        assert_eq!(due(&unstamped, "tenant-42_x", 0, 1_000), Due::Now);
        let moving = mapped(&others("a>b!", ""));
        assert_eq!(due(&moving, "tenant-42_x", 9_999, 0), Due::Owned);
        let onward = mapped(&others("b>c", "@5000"));
        assert_eq!(due(&onward, "tenant-42_x", 5_500, 1_000), Due::At(6_000));
    }

    #[test]
    fn a_retire_is_refused_without_a_map_or_for_a_local_name() {
        let live = LiveClusters::default();
        assert_eq!(check_due(&live, "logs", 0).unwrap_err().status(), 409);
        assert_eq!(
            check_due(&live, ".plugins-ml-config", 0)
                .unwrap_err()
                .status(),
            409
        );
    }
}
