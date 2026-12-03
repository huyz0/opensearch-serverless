//! What the owner of a managed index does when a shard's writer tells it the
//! shard's document count reached the threshold
//! (`internal:serverless/ism/threshold`): checks the index waits on a count,
//! verifies the whole index's count, and either evaluates the index at once
//! or tells the writer when to tell it again.
//!
//! A writer sees only its own shard, so it cannot compare with the policy's
//! count. If the sum over `S` shards is at least `N`, some shard holds at
//! least `ceil(N / S)`: the writer starts there, and each answer that is
//! short raises its threshold by the share of what is missing.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use oss_transport::actions::threshold::{ThresholdRequest, ThresholdResponse};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

use crate::ism_run::schedule::Scheduler;

/// The managed indices this node owns, as the scheduler knows them.
pub trait Waiting: Send + Sync {
    /// The count `index` waits on in its state, when this node owns it.
    fn wanted_count(&self, index: &str) -> Option<u64>;

    /// Evaluates `index` at `now` with `docs` verified; whether this node
    /// owns it.
    fn poke(&self, index: &str, docs: u64, now_ms: i64) -> bool;
}

impl Waiting for Scheduler {
    fn wanted_count(&self, index: &str) -> Option<u64> {
        Scheduler::wanted_count(self, index)
    }

    fn poke(&self, index: &str, docs: u64, now_ms: i64) -> bool {
        Scheduler::poke(self, index, docs, now_ms)
    }
}

/// An index's live documents, read from its shards' commit registers.
pub struct Verified {
    /// The documents of every shard together.
    pub total: u64,
    /// The index's shards.
    pub shards: u32,
    /// The documents each shard's register holds, by shard. A shard whose
    /// writer staged a commit its register does not hold yet counts fewer
    /// here than its writer reports.
    pub per_shard: Vec<u64>,
}

/// Reads the whole count of an index: one register read a shard.
pub trait Counts: Send + Sync {
    /// The count of the index `index` (with `uuid`), or None when a shard has
    /// no commit or one that does not say (a Java writer's).
    ///
    /// # Errors
    ///
    /// The reason a register could not be read.
    fn verify(&self, index: &str, uuid: &str) -> Result<Option<Verified>, String>;
}

/// Answers a threshold request on the owner of a managed index.
pub struct ThresholdHandler {
    waiting: Arc<dyn Waiting>,
    counts: Arc<dyn Counts>,
    /// What each shard's writer last reported, and when: a writer's staged
    /// commit reaches its register only at the checkpoint, so the registers
    /// alone read behind. Soft state, rebuilt by the writers' next reports.
    reported: Mutex<HashMap<(String, i32), (u64, i64)>>,
}

/// How long a report stands in place of a register that reads behind, in
/// milliseconds: two periods of the owner's repeat.
const REPORT_TTL_MS: i64 = 10 * 60 * 1000;

/// The most reports kept; past it all are dropped and the writers' next
/// reports make them again.
const MAX_REPORTS: usize = 100_000;

impl ThresholdHandler {
    /// A handler over `waiting` and `counts`.
    #[must_use]
    pub fn new(waiting: Arc<dyn Waiting>, counts: Arc<dyn Counts>) -> Self {
        Self {
            waiting,
            counts,
            reported: Mutex::new(HashMap::new()),
        }
    }

    /// The answer to `request` at `now_ms`.
    #[must_use]
    pub fn answer(&self, request: &ThresholdRequest, now_ms: i64) -> ThresholdResponse {
        let Some(wanted) = self.waiting.wanted_count(&request.index) else {
            // Not owned here, or not waiting on a count: nothing to tell it.
            return ThresholdResponse {
                settled: true,
                next: 0,
            };
        };
        // Not settled and told again at the next commit: the count could not be verified.
        let again = ThresholdResponse {
            settled: false,
            next: request.docs.saturating_add(1),
        };
        let Ok(Some(seen)) = self.counts.verify(&request.index, &request.uuid) else {
            return again;
        };
        let total = self.merged(request, &seen, now_ms);
        if total >= wanted {
            return if self.waiting.poke(&request.index, total, now_ms) {
                self.forget(&request.uuid);
                ThresholdResponse {
                    settled: true,
                    next: 0,
                }
            } else {
                again
            };
        }
        // Short by `wanted - total`: this shard's share of it, rounded up.
        let missing = wanted.saturating_sub(total);
        let share = missing.div_ceil(u64::from(seen.shards.max(1)));
        ThresholdResponse {
            settled: false,
            next: request.docs.saturating_add(share.max(1)),
        }
    }
}

impl ThresholdHandler {
    /// The index's count with each shard at the larger of its register and
    /// its writer's fresh report, this request's included.
    fn merged(&self, request: &ThresholdRequest, seen: &Verified, now_ms: i64) -> u64 {
        let mut reported = self.reported.lock().unwrap_or_else(PoisonError::into_inner);
        if reported.len() >= MAX_REPORTS {
            reported.clear();
        }
        // ALLOC: one entry a reporting shard, bounded by MAX_REPORTS.
        reported.insert(
            (request.uuid.clone(), request.shard),
            (request.docs, now_ms),
        );
        let mut total = 0u64;
        for (shard, registered) in seen.per_shard.iter().enumerate() {
            let at = i32::try_from(shard).unwrap_or(i32::MAX);
            let held = reported
                .get(&(request.uuid.clone(), at))
                .filter(|(_, when)| now_ms.saturating_sub(*when) < REPORT_TTL_MS)
                .map_or(0, |(docs, _)| *docs);
            total = total.saturating_add((*registered).max(held));
        }
        // A verification that gave no per-shard counts stands as it is.
        if seen.per_shard.is_empty() {
            return seen.total;
        }
        total
    }

    /// Drops the reports of `uuid`: its index was evaluated.
    fn forget(&self, uuid: &str) {
        self.reported
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(u, _), _| u != uuid);
    }
}

impl crate::ism_watch::Waits for Scheduler {
    fn waiting(&self) -> Vec<(String, u64)> {
        Scheduler::waiting(self)
    }
}

impl crate::ism_watch::LocalAnswer for ThresholdHandler {
    fn answer(&self, request: &ThresholdRequest, now_ms: i64) -> ThresholdResponse {
        ThresholdHandler::answer(self, request, now_ms)
    }
}

impl Handler for ThresholdHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let asked = ThresholdRequest::read(&mut Input::new(request.message))
            .map_err(|_| RemoteException::status("malformed threshold request", "BAD_REQUEST"))?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        self.answer(&asked, now)
            .write(out)
            .map_err(|_| RemoteException::status("threshold answer", "INTERNAL_SERVER_ERROR"))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    struct Fake {
        wanted: Option<u64>,
        seen: Mutex<Option<(u64, u32)>>,
        pokes: Mutex<Vec<(String, u64, i64)>>,
        reads: Mutex<u32>,
    }

    impl Waiting for Fake {
        fn wanted_count(&self, _: &str) -> Option<u64> {
            self.wanted
        }

        fn poke(&self, index: &str, docs: u64, now_ms: i64) -> bool {
            self.pokes
                .lock()
                .unwrap()
                .push((index.into(), docs, now_ms));
            true
        }
    }

    impl Counts for Fake {
        fn verify(&self, _: &str, _: &str) -> Result<Option<Verified>, String> {
            let mut reads = self.reads.lock().unwrap();
            *reads = reads.saturating_add(1);
            Ok(self.seen.lock().unwrap().map(|(total, shards)| Verified {
                total,
                shards,
                per_shard: Vec::new(),
            }))
        }
    }

    fn fake(wanted: Option<u64>, seen: Option<(u64, u32)>) -> Arc<Fake> {
        Arc::new(Fake {
            wanted,
            seen: Mutex::new(seen),
            pokes: Mutex::default(),
            reads: Mutex::default(),
        })
    }

    fn ask(f: &Arc<Fake>, docs: u64) -> ThresholdResponse {
        let h = ThresholdHandler::new(f.clone(), f.clone());
        h.answer(
            &ThresholdRequest {
                index: "logs".into(),
                uuid: "u".into(),
                shard: 0,
                docs,
            },
            5_000,
        )
    }

    #[test]
    fn an_index_not_waiting_on_a_count_is_settled_and_costs_no_read() {
        let f = fake(None, Some((1_000, 1)));
        assert_eq!(
            ask(&f, 1_000),
            ThresholdResponse {
                settled: true,
                next: 0
            }
        );
        assert_eq!(*f.reads.lock().unwrap(), 0);
        assert!(f.pokes.lock().unwrap().is_empty());
    }

    #[test]
    fn a_verified_count_at_the_threshold_evaluates_the_index_once() {
        let f = fake(Some(100), Some((120, 2)));
        assert_eq!(
            ask(&f, 60),
            ThresholdResponse {
                settled: true,
                next: 0
            }
        );
        assert_eq!(*f.pokes.lock().unwrap(), [("logs".to_string(), 120, 5_000)]);
        assert_eq!(*f.reads.lock().unwrap(), 1);
    }

    #[test]
    fn a_count_exactly_at_the_threshold_is_enough() {
        let f = fake(Some(100), Some((100, 1)));
        assert!(ask(&f, 100).settled);
        assert_eq!(f.pokes.lock().unwrap().len(), 1);
        let f = fake(Some(100), Some((99, 1)));
        assert_eq!(
            ask(&f, 99),
            ThresholdResponse {
                settled: false,
                next: 100
            }
        );
    }

    #[test]
    fn a_short_count_raises_the_writers_threshold_by_its_share_of_what_is_missing() {
        // 4 shards, 100 wanted, 60 seen: 40 missing, 10 a shard
        let f = fake(Some(100), Some((60, 4)));
        assert_eq!(
            ask(&f, 25),
            ThresholdResponse {
                settled: false,
                next: 35
            }
        );
        assert!(f.pokes.lock().unwrap().is_empty());
    }

    struct Registers(Vec<u64>);

    impl Counts for Registers {
        fn verify(&self, _: &str, _: &str) -> Result<Option<Verified>, String> {
            Ok(Some(Verified {
                total: self.0.iter().sum(),
                shards: u32::try_from(self.0.len()).unwrap(),
                per_shard: self.0.clone(),
            }))
        }
    }

    fn report(h: &ThresholdHandler, shard: i32, docs: u64, now: i64) -> ThresholdResponse {
        h.answer(
            &ThresholdRequest {
                index: "logs".into(),
                uuid: "u".into(),
                shard,
                docs,
            },
            now,
        )
    }

    #[test]
    fn a_register_behind_its_writer_counts_the_writers_report() {
        let f = fake(Some(90), None);
        let h = ThresholdHandler::new(f.clone(), Arc::new(Registers(vec![10, 50])));
        // shard 0's register holds 10 but its writer reports 40: 40 + 50
        assert!(report(&h, 0, 40, 5_000).settled);
        assert_eq!(*f.pokes.lock().unwrap(), [("logs".to_string(), 90, 5_000)]);
    }

    #[test]
    fn a_shards_earlier_report_stands_for_its_register_until_it_expires() {
        let f = fake(Some(100), None);
        let h = ThresholdHandler::new(f.clone(), Arc::new(Registers(vec![10, 20])));
        // 40 + 20 = 60 of 100: short
        assert!(!report(&h, 0, 40, 1_000).settled);
        // shard 1 reports 60: 40 (remembered) + 60 = 100
        assert!(report(&h, 1, 60, 2_000).settled);
        assert_eq!(f.pokes.lock().unwrap().len(), 1);
        // the index was evaluated: the reports are dropped, so shard 1's
        // alone is 10 + 60 = 70 of 100
        let f = fake(Some(100), None);
        let h = ThresholdHandler::new(f.clone(), Arc::new(Registers(vec![10, 20])));
        assert!(!report(&h, 0, 40, 1_000).settled);
        // past the ttl the report of shard 0 no longer stands for its register
        assert!(!report(&h, 1, 60, 1_000 + REPORT_TTL_MS).settled);
        assert!(f.pokes.lock().unwrap().is_empty());
    }

    #[test]
    fn an_unverifiable_count_is_asked_again_at_the_next_commit() {
        let f = fake(Some(100), None);
        assert_eq!(
            ask(&f, 25),
            ThresholdResponse {
                settled: false,
                next: 26
            }
        );
        assert!(f.pokes.lock().unwrap().is_empty());
    }
}
