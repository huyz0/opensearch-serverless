//! The refresh ticker: once an hour a node asks the schedule which of the
//! datasources are due and starts the refresh of each it wins.

use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::Ip2Geo;

/// The default time between ticks.
pub const DEFAULT_TICK_SECS: u64 = 3600;

/// The most seconds a tick period may be.
const MAX_TICK_SECS: u64 = 86_400;

/// The milliseconds since the epoch.
fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The tick period from `OSS_GEOSPATIAL_REFRESH_TICK_SECS`, 1 to 86,400,
/// or the default.
pub(super) fn period_from_env() -> Duration {
    let secs = std::env::var("OSS_GEOSPATIAL_REFRESH_TICK_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|n| (1..=MAX_TICK_SECS).contains(n))
        .unwrap_or(DEFAULT_TICK_SECS);
    Duration::from_secs(secs)
}

impl Ip2Geo {
    /// Records a new datasource in the schedule and claims the slot it was
    /// created in, so no node refreshes it again before its next slot. Best
    /// effort: a failure leaves the datasource to its next put.
    pub(super) fn track(&self, name: &str, interval_days: u64) {
        let _ = self.schedule.register(name);
        let _ = self.schedule.due(name, interval_days, now_millis());
    }

    /// Takes a deleted datasource out of the schedule.
    pub(super) fn untrack(&self, name: &str) {
        let _ = self.schedule.unregister(name);
    }

    /// Starts the refresh of each datasource whose slot at `now_millis` this
    /// node wins, and returns how many. A name registered whose definition is
    /// gone leaves the schedule.
    pub fn tick(&self, now_millis: u64) -> usize {
        let Ok(names) = self.schedule.names() else {
            return 0;
        };
        let mut started = 0usize;
        for name in names {
            let Ok(found) = self.sources.get(&name) else {
                continue;
            };
            let Some(def) = found else {
                let _ = self.schedule.unregister(&name);
                continue;
            };
            if matches!(
                self.schedule
                    .due(&name, def.update_interval_in_days, now_millis),
                Ok(true)
            ) {
                self.start(&name, &def.endpoint);
                started = started.saturating_add(1);
            }
        }
        started
    }
}

/// Ticks `service` every `period`, with up to a tenth of it added once so
/// the nodes of a fleet do not all ask together, until the service is gone.
pub(super) fn spawn(service: &Arc<Ip2Geo>, period: Duration) {
    let weak: Weak<Ip2Geo> = Arc::downgrade(service);
    let jitter = Duration::from_millis(u64::from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos())
            % 1_000_000,
    ))
    .min(period.div_f64(10.0));
    let _ = std::thread::Builder::new()
        .name("ip2geo-tick".to_owned())
        .spawn(move || {
            std::thread::sleep(period.saturating_add(jitter));
            while let Some(service) = weak.upgrade() {
                // The shared job loop owns the tick once it has adopted it.
                if !service.adopted.load(std::sync::atomic::Ordering::Relaxed) {
                    service.tick(now_millis());
                }
                drop(service);
                std::thread::sleep(period);
            }
        });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use oss_blob::{BlobStore, Emulator};

    use super::super::Ip2Geo;
    use crate::ip2geo::Definition;
    use crate::ml_route::Outbound;

    const DAY: u64 = 86_400_000;

    fn service(store: &Arc<dyn BlobStore>) -> Ip2Geo {
        let outbound = Outbound::new(
            crate::notifications_route::system_lookup(),
            crate::ml_route::Policy::from_env(),
            crate::ml_route::Limits::default(),
        );
        Ip2Geo::new(
            store,
            "b/",
            outbound,
            vec!["geoip.example".to_owned()],
            1 << 20,
            std::env::temp_dir().join("oss-ip2geo-tick-test"),
        )
        .expect("service")
    }

    // docs/specs/geospatial slice 10
    #[test]
    fn a_tick_starts_the_refresh_of_a_datasource_whose_slot_came_round() {
        let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(64 << 20, 1));
        let a = service(&store);
        let b = service(&store);
        let def = Definition {
            endpoint: "https://not-allowed.example/m.json".to_owned(),
            update_interval_in_days: 3,
        };
        a.sources.put("geo", &def).expect("put");
        a.track("geo", 3);
        // Both nodes see the creation's slot as already claimed.
        let creation = super::now_millis();
        assert_eq!(a.tick(creation), 0);
        assert_eq!(b.tick(creation), 0);
        // The next slot is won by one of them only.
        let next = creation + 3 * DAY;
        assert_eq!(a.tick(next) + b.tick(next), 1);
    }

    // docs/specs/geospatial slice 10
    #[test]
    fn a_name_whose_definition_is_gone_leaves_the_schedule() {
        let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(64 << 20, 1));
        let a = service(&store);
        a.schedule.register("ghost").expect("register");
        assert_eq!(a.tick(DAY), 0);
        assert!(a.schedule.names().expect("names").is_empty());
    }
}

#[cfg(test)]
mod job_tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use oss_blob::{BlobStore, Emulator};

    use super::super::{Ip2Geo, RefreshKind};
    use crate::ip2geo::Definition;
    use crate::job_loop::JobKind;
    use crate::ml_route::Outbound;

    const DAY: i64 = 86_400_000;
    const HOUR: i64 = 3_600_000;

    fn service(store: &Arc<dyn BlobStore>) -> Arc<Ip2Geo> {
        let outbound = Outbound::new(
            crate::notifications_route::system_lookup(),
            crate::ml_route::Policy::from_env(),
            crate::ml_route::Limits::default(),
        );
        Arc::new(
            Ip2Geo::new(
                store,
                "b/",
                outbound,
                vec!["geoip.example".to_owned()],
                1 << 20,
                std::env::temp_dir().join("oss-ip2geo-job-test"),
            )
            .expect("service"),
        )
    }

    // docs/specs/job-framework slice 3
    #[test]
    fn the_kind_lists_once_a_period_and_a_slot_is_won_by_one_node() {
        let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(64 << 20, 1));
        let (a, b) = (service(&store), service(&store));
        let def = Definition {
            endpoint: "https://not-allowed.example/m.json".to_owned(),
            update_interval_in_days: 3,
        };
        a.sources.put("geo", &def).expect("put");
        a.track("geo", 3);
        let (ka, kb) = (RefreshKind::adopt(&a, HOUR), RefreshKind::adopt(&b, HOUR));
        assert!(a.adopted.load(Ordering::Relaxed), "the ticker stands down");
        let t0 = i64::try_from(super::now_millis()).expect("fits");
        // The first pass only starts the clock; a pass inside the period reads nothing.
        assert!(ka.collect(t0, &[]).is_empty());
        assert!(ka.collect(t0 + HOUR - 1, &[]).is_empty());
        let (la, lb) = (ka.collect(t0 + HOUR, &[]), {
            assert!(kb.collect(t0, &[]).is_empty());
            kb.collect(t0 + HOUR, &[])
        });
        assert_eq!((la.len(), lb.len()), (1, 1));
        assert_eq!(ka.tenant(&la[0]), "_default_");
        // Both list it; only one wins the slot a few days on.
        let next = t0 + 3 * DAY;
        ka.execute(&la[0], next);
        kb.execute(&lb[0], next);
        let ran = [&a, &b]
            .iter()
            .filter(|s| s.shared.failed.lock().expect("lock").contains_key("geo"))
            .count();
        assert_eq!(
            ran, 1,
            "the refresh ran on exactly one node (and failed on the host)"
        );
    }
}
