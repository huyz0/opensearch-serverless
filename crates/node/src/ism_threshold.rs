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

use std::sync::Arc;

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
}

impl ThresholdHandler {
    /// A handler over `waiting` and `counts`.
    #[must_use]
    pub fn new(waiting: Arc<dyn Waiting>, counts: Arc<dyn Counts>) -> Self {
        Self { waiting, counts }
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
        if seen.total >= wanted {
            return if self.waiting.poke(&request.index, seen.total, now_ms) {
                ThresholdResponse {
                    settled: true,
                    next: 0,
                }
            } else {
                again
            };
        }
        // Short by `wanted - total`: this shard's share of it, rounded up.
        let missing = wanted.saturating_sub(seen.total);
        let share = missing.div_ceil(u64::from(seen.shards.max(1)));
        ThresholdResponse {
            settled: false,
            next: request.docs.saturating_add(share.max(1)),
        }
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
            Ok(self
                .seen
                .lock()
                .unwrap()
                .map(|(total, shards)| Verified { total, shards }))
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
