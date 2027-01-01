//! `POST /_serverless/slot_moves/_retire?index=<name>`: the source's retire
//! of its copy of an index a move sealed and ended at another cluster
//! (`docs/specs/serverless-clusters` AC-37), on a route no slot divert
//! places, as the seal is.
//!
//! The copy is deleted only when, as this node's map reads, another cluster
//! owns the name's slot, the slot does not move to this cluster, and the
//! slot's gained time is at least [`LiveClusters::retire_hold_ms`] ago; and
//! the index's own record holds the slot seal: the one delete the seal and
//! the change check let pass. A name whose slot this cluster owns or gains
//! is refused 409; so is one held before the hold ends (type
//! `serverless_slot_retire_held_exception`, its reason naming when it
//! ends), and one in a slot whose gained time the map no longer gives, as
//! the hold cannot be judged. A backing index of a data stream is refused:
//! moves take none. An index that is not sealed is never retired (409
//! `serverless_slot_unsealed_exception`): a name another cluster owns that
//! this one holds unsealed did not come from a move and is left for an
//! administrator. The map is read once, before the delete.
//!
//! Cost: the delete's own (a descriptor read, the heads' reads, the intent
//! and the purge), nothing when refused by the map; a sealed refusal reads
//! the descriptor once.

use oss_coordinator::indices::admin::BACKING_INDEX_PREFIX;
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
    /// Another cluster owns the slot, and the map no longer says since when.
    Unstamped,
    /// This cluster owns the slot, or gains it: nothing moved away.
    Owned,
}

/// Whether `name`, held here, may be retired at `now_ms` under `mapped`
/// and a hold of `hold_ms`.
fn due(mapped: &Mapped, name: &str, now_ms: u64, hold_ms: u64) -> Due {
    let at = mapped.map().place_name(name);
    if at.owner == mapped.this() || at.target == Some(mapped.this()) {
        return Due::Owned;
    }
    match at.gained_ms.map(|gained| gained.saturating_add(hold_ms)) {
        None => Due::Unstamped,
        Some(end) if end > now_ms => Due::At(end),
        Some(_) => Due::Now,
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
        // ALLOC: one name a request.
        let principal = req.principal().unwrap_or_default().to_owned();
        let retired = self.deletes.retire(&index, None, &principal);
        req.body().release(self.deletes.remove_bytes());
        let retired = retired.map_err(|e| {
            crate::route_util::meta_failed(&e, 503, "serverless_slot_unavailable_exception")
        })?;
        // ALLOC: one short answer.
        let body = match retired {
            Some(aliases_left) => {
                format!(r#"{{"retired":true,"aliases_left":{aliases_left}}}"#)
            }
            None => r#"{"retired":false}"#.to_owned(),
        };
        resp.send(200, JSON, body.as_bytes())
    }
}

/// Refuses a retire of `index` at `now_ms` unless `live`'s map lets it.
fn check_due(live: &LiveClusters, index: &str, now_ms: u64) -> Result<(), RestError> {
    if is_local(index) || index.starts_with(BACKING_INDEX_PREFIX) {
        // ALLOC: error path; one message.
        return Err(move_refusal(format!(
            "[{index}] is never moved, so never retired"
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
            // ALLOC: error path; one message.
            return Err(move_refusal(format!(
                "no slot map is set, so [{index}] moved nowhere"
            )));
        }
    };
    match due(&mapped, index, now_ms, live.retire_hold_ms()) {
        Due::Now => Ok(()),
        Due::At(end) => Err(refuse(
            409,
            "serverless_slot_retire_held_exception",
            // ALLOC: error path; one message.
            format!("[{index}] moved away; its copy here is retired from [{end}] ms"),
        )),
        // ALLOC: error path; one message.
        Due::Unstamped => Err(move_refusal(format!(
            "the slot map no longer says when the slot of [{index}] was gained, so the hold cannot be judged; an administrator deletes the copy"
        ))),
        // ALLOC: error path; one message.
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
        assert_eq!(due(&unstamped, "tenant-42_x", 0, 1_000), Due::Unstamped);
        let moving = mapped(&others("a>b!", ""));
        assert_eq!(due(&moving, "tenant-42_x", 9_999, 0), Due::Owned);
        // A slot moving here holds the target's copy, never a leftover.
        let arriving = mapped(&others("b>a", "@1"));
        assert_eq!(due(&arriving, "tenant-42_x", 9_999, 0), Due::Owned);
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
        let held: &[(&str, &str)] = &[
            (SLOTS_KEY, "3;_;0-16383=b@1"),
            (SELF_KEY, "a"),
            (ORIGINS_KEY, "a=http://h:1,b=http://h:2"),
        ];
        live.apply(&held);
        assert!(check_due(&live, "logs", u64::MAX).is_ok());
        assert_eq!(
            check_due(&live, ".ds-logs-000001", u64::MAX)
                .unwrap_err()
                .status(),
            409
        );
        let unread: &[(&str, &str)] = &[(SLOTS_KEY, "not a map"), (SELF_KEY, "a")];
        live.apply(&unread);
        assert_eq!(
            check_due(&live, "logs", u64::MAX).unwrap_err().status(),
            503
        );
    }

    #[test]
    fn the_hold_is_never_shorter_than_the_gain_pause_and_its_skew() {
        let live = LiveClusters::default();
        assert_eq!(live.retire_hold_ms(), 3_900_000);
        let held: &[(&str, &str)] = &[
            ("serverless.clusters.retire_hold_seconds", "390"),
            ("serverless.clusters.gain_pause_seconds", "600"),
        ];
        live.apply(&held);
        assert_eq!(live.retire_hold_ms(), 610_000);
        let held: &[(&str, &str)] = &[
            ("serverless.clusters.retire_hold_seconds", "7200"),
            ("serverless.clusters.gain_pause_seconds", "600"),
        ];
        live.apply(&held);
        assert_eq!(live.retire_hold_ms(), 7_200_000);
    }
}
