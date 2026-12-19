//! The register seam over a group reached through some exchange ([ADR
//! 0904] T5): turns calls into requests and replies into the seam's
//! answers, with the seam's contract that an `Err` may hide an applied
//! write.
//!
//! [ADR 0904]: ../../../docs/adr/0904-the-state-role-speaks-over-the-transport.md

use oss_blob::error::{BlobError, BlobResult};
use oss_blob::register::{RegisterRead, SwapOutcome};
use oss_blob::state::{StateStore, WatchEvent, Watched};
use oss_blob::store::ListPage;

use crate::command::{Change, Op, Query, Reply};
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

    /// The changes to registers under `prefix` after apply index `after`
    /// (0 for none seen), at most `max`, with the token to ask with next;
    /// `None` when `after` is older than the changes the group keeps, and
    /// the caller takes [`GroupStore::head`], lists the registers again and
    /// resumes from that head.
    ///
    /// # Errors
    /// The group did not answer, or answered something else.
    pub fn changes(
        &self,
        after: u64,
        prefix: &str,
        max: usize,
    ) -> BlobResult<Option<(Vec<Change>, u64)>> {
        let ask = Request::Query(Query::Changes {
            after,
            prefix: prefix.to_owned(),
            max,
        });
        match self.ask(&ask)? {
            Reply::Changes { events, token } => Ok(Some((events, token))),
            Reply::TooOld => Ok(None),
            _ => Err(BlobError::Unavailable),
        }
    }

    /// The apply index the group is at now. A reader that lists the
    /// registers (after a `None` from [`GroupStore::changes`], or at start)
    /// takes this first and resumes from it: what the list already holds
    /// comes again as changes, to be applied by generation.
    ///
    /// # Errors
    /// The group did not answer, or answered something else.
    pub fn head(&self) -> BlobResult<u64> {
        match self.changes(0, "", 0)? {
            Some((_, token)) => Ok(token),
            None => Err(BlobError::Unavailable),
        }
    }

    fn draw(&self) -> BlobResult<u64> {
        self.exchange.draw().ok_or(BlobError::Unavailable)
    }
}

impl<E: Exchange> StateStore for GroupStore<E> {
    /// Watches `prefix` from apply index `after` (`None`: the head now).
    /// The group's leader holds the answer up to `hold` while nothing
    /// changed (clamped to 20 s); `TooOld` when the changes after `after`
    /// are no longer kept or the group does not serve every key under
    /// `prefix`.
    fn watch(
        &self,
        prefix: &str,
        after: Option<u64>,
        max: usize,
        hold: std::time::Duration,
    ) -> BlobResult<Option<Watched>> {
        let ask = watch_request(prefix, after, max, hold);
        watched(self.ask(&ask)?)
    }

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
    // LIST: one read of the leader's map after a ReadIndex round, with the
    // values; no store request.
    fn list_values(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_bytes: usize,
        visit: &mut dyn FnMut(&str, u64, &[u8]),
    ) -> BlobResult<Option<ListPage>> {
        let page = Request::Query(Query::ListValues {
            prefix: prefix.to_owned(),
            start_after: start_after.map(str::to_owned),
            max_bytes: u64::try_from(max_bytes).unwrap_or(u64::MAX),
        });
        match self.ask(&page)? {
            Reply::Values { entries, truncated } => {
                for (k, generation, value) in &entries {
                    visit(k, *generation, value);
                }
                Ok(Some(ListPage {
                    keys: entries.len(),
                    truncated,
                }))
            }
            _ => Err(BlobError::Unavailable),
        }
    }
}

/// A watch's request: `prefix` from `after`, at most `max` changes, held up
/// to `hold` (clamped to [`crate::command::MAX_WATCH_HOLD_MS`]).
pub(crate) fn watch_request(
    prefix: &str,
    after: Option<u64>,
    max: usize,
    hold: std::time::Duration,
) -> Request {
    let hold_ms = u64::try_from(hold.as_millis())
        .unwrap_or(u64::MAX)
        .min(crate::command::MAX_WATCH_HOLD_MS);
    Request::Query(Query::Watch {
        after,
        prefix: prefix.to_owned(),
        max,
        hold_ms,
    })
}

/// A watch's answer as the seam gives it; any other reply is unavailable.
pub(crate) fn watched(reply: Reply) -> BlobResult<Option<Watched>> {
    match reply {
        Reply::Watched {
            events,
            token,
            more,
        } => Ok(Some(Watched::Changes {
            events: events
                .into_iter()
                .map(|c| WatchEvent {
                    key: c.key,
                    generation: c.generation,
                })
                .collect(),
            token,
            more,
        })),
        Reply::TooOld => Ok(Some(Watched::TooOld)),
        _ => Err(BlobError::Unavailable),
    }
}
