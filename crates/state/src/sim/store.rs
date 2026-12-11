//! A [`StateStore`] over a simulated cluster, so the conformance kit holds
//! the group to the seam's contract.

use std::sync::Mutex;

use oss_blob::error::{BlobError, BlobResult};
use oss_blob::register::{RegisterRead, SwapOutcome};
use oss_blob::state::StateStore;
use oss_blob::store::ListPage;

use super::cluster::{Event, Req, Sim};
use super::config::SimConfig;
use crate::command::{Op, Query, Reply};

const WAIT_TICKS: u64 = 400;

/// A group of replicas, simulated, behind the register seam. Each call
/// drives the simulation until it is answered; a call that is not
/// (`WAIT_TICKS` of virtual time) is an `Err`, as an ambiguous one is.
pub struct SimStore {
    sim: Mutex<Sim>,
}

impl SimStore {
    /// A calm 3-replica group with the given seed.
    pub fn new(seed: u64) -> Self {
        Self::with(SimConfig::new(seed))
    }

    /// A group of the given shape.
    pub fn with(cfg: SimConfig) -> Self {
        Self {
            sim: Mutex::new(Sim::new(cfg)),
        }
    }

    /// Runs `f` on the simulation.
    pub fn with_sim<T>(&self, f: impl FnOnce(&mut Sim) -> T) -> T {
        let mut sim = self
            .sim
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut sim)
    }

    /// Sends `body` and returns the group's answer as it is, a
    /// `WrongRange` or `Moving` included.
    ///
    /// # Errors
    /// No answer came in time.
    pub fn raw(&self, body: Req) -> BlobResult<Reply> {
        self.call(body)
    }

    fn call(&self, body: Req) -> BlobResult<Reply> {
        self.with_sim(|sim| {
            let req = sim.next_req;
            sim.next_req = sim.next_req.saturating_add(0x1_0000_0000);
            let mut node = sim.leader().unwrap_or(0);
            let mut sent = false;
            let deadline = sim.now.saturating_add(WAIT_TICKS.saturating_mul(4));
            while sim.now < deadline {
                if !sent {
                    sim.schedule(
                        1,
                        Event::Request {
                            node,
                            req,
                            body: body.clone(),
                        },
                    );
                    sent = true;
                }
                sim.advance();
                match sim.answers.remove(&req) {
                    Some(Reply::NotLeader(hint)) => {
                        node = hint.or_else(|| sim.leader()).unwrap_or(node);
                        for _ in 0..4 {
                            sim.advance();
                        }
                        sent = false;
                    }
                    Some(Reply::Busy) => sent = false,
                    Some(Reply::Ambiguous) | None => {}
                    Some(reply) => return Ok(reply),
                }
            }
            Err(BlobError::Unavailable)
        })
    }

    fn write(&self, op: Op) -> BlobResult<Reply> {
        match self.call(Req::Op(op))? {
            Reply::Refused(why) if why.contains("full") => Err(BlobError::CapacityExceeded),
            Reply::Refused(why) => Err(BlobError::InvalidArgument(why)),
            other => Ok(other),
        }
    }
}

impl StateStore for SimStore {
    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        match self.call(Req::Query(Query::Get {
            key: key.to_owned(),
        }))? {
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
            Reply::Refused(why) => Err(BlobError::InvalidArgument(why)),
            _ => Err(BlobError::Unavailable),
        }
    }

    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        let rand = self.with_sim(|s| s.rng.draw());
        match self.write(Op::Swap {
            key: key.to_owned(),
            expected,
            value: value.to_vec(),
            rand,
        })? {
            Reply::Swap(o) => Ok(o),
            _ => Err(BlobError::Unavailable),
        }
    }

    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        let rand = self.with_sim(|s| s.rng.draw());
        match self.write(Op::Create {
            key: key.to_owned(),
            value: value.to_vec(),
            rand,
        })? {
            Reply::Swap(o) => Ok(o),
            _ => Err(BlobError::Unavailable),
        }
    }

    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool> {
        match self.write(Op::Delete {
            key: key.to_owned(),
            expected,
        })? {
            Reply::Deleted(b) => Ok(b),
            _ => Err(BlobError::Unavailable),
        }
    }

    // LIST: one read of the leader's map after a ReadIndex round; no store
    // request.
    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        match self.call(Req::Query(Query::List {
            prefix: prefix.to_owned(),
            start_after: start_after.map(str::to_owned),
            max: max_keys,
        }))? {
            Reply::Page { keys, truncated } => {
                for (k, len) in &keys {
                    visit(k, *len);
                }
                Ok(ListPage {
                    keys: keys.len(),
                    truncated,
                })
            }
            Reply::Refused(why) => Err(BlobError::InvalidArgument(why)),
            _ => Err(BlobError::Unavailable),
        }
    }
}
