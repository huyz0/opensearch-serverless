//! The register seam over a group reached through some exchange ([ADR
//! 0904] T5): turns calls into requests and replies into the seam's
//! answers, with the seam's contract that an `Err` may hide an applied
//! write.
//!
//! [ADR 0904]: ../../../docs/adr/0904-the-state-role-speaks-over-the-transport.md

use oss_blob::error::{BlobError, BlobResult};
use oss_blob::register::{RegisterRead, SwapOutcome};
use oss_blob::state::StateStore;
use oss_blob::store::ListPage;

use crate::command::{Op, Query, Reply};
use crate::wire::Request;

/// How requests reach the group. An implementation finds the leader and
/// retries what a `NotLeader` or `Busy` answer says was not proposed; it
/// never retries a request that may have been proposed, and answers
/// [`Reply::Ambiguous`] for a write whose fate it cannot tell.
pub trait Exchange: Send + Sync {
    /// Sends `request` and returns the group's answer, or `None` when no
    /// answer came in time.
    fn exchange(&self, request: &Request) -> Option<Reply>;

    /// A random draw for the first generation of a register the group
    /// creates.
    fn draw(&self) -> Option<u64>;
}

/// The group as a [`StateStore`].
pub struct GroupStore<E> {
    exchange: E,
}

impl<E: Exchange> GroupStore<E> {
    /// A store over `exchange`.
    pub const fn new(exchange: E) -> Self {
        Self { exchange }
    }

    fn ask(&self, request: &Request) -> BlobResult<Reply> {
        match self.exchange.exchange(request) {
            Some(Reply::Ambiguous | Reply::Busy | Reply::NotLeader(_)) | None => {
                Err(BlobError::Unavailable)
            }
            Some(Reply::Refused(why)) if why.contains("full") => Err(BlobError::CapacityExceeded),
            Some(Reply::Refused(why)) => Err(BlobError::InvalidArgument(why)),
            Some(reply) => Ok(reply),
        }
    }

    fn draw(&self) -> BlobResult<u64> {
        self.exchange.draw().ok_or(BlobError::Unavailable)
    }
}

impl<E: Exchange> StateStore for GroupStore<E> {
    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        let get = Request::Query(Query::Get {
            key: key.to_owned(),
        });
        match self.ask(&get)? {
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
            rand: self.draw()?,
        };
        match self.ask(&Request::Op(op))? {
            Reply::Swap(o) => Ok(o),
            _ => Err(BlobError::Unavailable),
        }
    }

    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        let op = Op::Create {
            key: key.to_owned(),
            value: value.to_vec(),
            rand: self.draw()?,
        };
        match self.ask(&Request::Op(op))? {
            Reply::Swap(o) => Ok(o),
            _ => Err(BlobError::Unavailable),
        }
    }

    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool> {
        let op = Op::Delete {
            key: key.to_owned(),
            expected,
        };
        match self.ask(&Request::Op(op))? {
            Reply::Deleted(applied) => Ok(applied),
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
        let page = Request::Query(Query::List {
            prefix: prefix.to_owned(),
            start_after: start_after.map(str::to_owned),
            max: max_keys,
        });
        match self.ask(&page)? {
            Reply::Page { keys, truncated } => {
                for (k, len) in &keys {
                    visit(k, *len);
                }
                Ok(ListPage {
                    keys: keys.len(),
                    truncated,
                })
            }
            _ => Err(BlobError::Unavailable),
        }
    }
}
