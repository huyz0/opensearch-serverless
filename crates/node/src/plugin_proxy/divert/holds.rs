//! Whether the stock cluster holds a name, asked before a write to a name
//! the catalog does not hold is placed: a
//! `GET /<name>/_settings/index.default_pipeline` carrying the client's
//! credentials. Only Java's `200` sends the write there, and only
//! its `404` serves it here, so an auto-create makes an unlisted index and
//! never an index on Java (ADR 0218 section 9). Any other answer refuses
//! the write: Java's `401` or `403` as Java's own judgement, anything else
//! or no answer as unavailable. Guessing either way would create an index
//! on Java, or a local one shadowing Java's.
//!
//! A `200` naming an index with a default pipeline is told apart: such a
//! pipeline may change a document's `_index`, and Java then auto-creates
//! the new name, which a route node cannot see or stop (a final pipeline
//! cannot change it). The divert refuses such a write unless
//! `serverless.stock.forward_default_pipeline` allows it.
//!
//! A `200` or `404` is kept for one window and for the origin it came from,
//! so a busy writer asks once a window a node, not once a request, and a
//! changed upstream is asked afresh. A create asks afresh
//! ([`Holds::place_fresh`]): a kept answer may have been given to one
//! client's credentials, and a create must not rest on it. Only an answer
//! the route node asked as itself less than [`FRESH`] ago is taken, so the
//! two checks of one create ask once; a client's write never takes an
//! answer the route node asked as itself, which its identity may have seen
//! more of than the client may. Questions in flight are bounded.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How old an answer asked with no credentials a create may take.
pub(crate) const FRESH: Duration = Duration::from_secs(1);

/// The most answers kept; past it, they are all dropped.
pub(crate) const MAX_KEPT: usize = 4_096;

/// What the stock cluster says of a name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Says {
    /// `200`: an index, alias or data stream has it, and no index of it
    /// has a default pipeline.
    Holds,
    /// `200`, and an index of it has this default pipeline, which may
    /// send a document to another index.
    Reroutes(Arc<str>),
    /// `200`, with more indices behind the name than a question reads.
    TooMany,
    /// `404`: nothing has it.
    Lacks,
    /// `401` or `403`: Java would not say, to these credentials.
    Denied(u16),
    /// Anything else, or no answer.
    Unsure,
}

/// Where a write goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Place {
    /// To the stock cluster.
    There,
    /// The stock cluster holds it under this default pipeline.
    Reroutes(Arc<str>),
    /// The stock cluster holds it, behind more indices than are checked.
    TooMany,
    /// Here.
    Here,
    /// Refused with Java's status.
    Denied(u16),
    /// Refused as unavailable: Java gave no answer that places it.
    Unknown,
    /// Refused: too many questions in flight.
    Busy,
}

/// Who asks the stock cluster a question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Asker<'a> {
    /// A client, with its `authorization` header, if any.
    Client(Option<&'a str>),
    /// The route node itself, as its own identity.
    Route,
}

/// One question to the stock cluster: whether it holds a name.
pub(crate) trait Ask: Send + Sync {
    /// Java's answer for `name`, asked by `asker`.
    fn ask(&self, name: &str, asker: Asker<'_>) -> Says;

    /// Whether the stock cluster runs the security plugin, or `None` when
    /// it did not say; asked as the route node.
    fn secured(&self) -> Option<bool>;

    /// The stock cluster's `cluster_uuid`, asked as the route node
    /// (`GET /`); `None` when it did not say. Asked only of a cluster that
    /// runs the security plugin.
    fn cluster_uuid(&self) -> Option<Arc<str>> {
        None
    }
}

/// Java's answers, kept for a window.
pub(crate) struct Holds {
    ask: Box<dyn Ask>,
    window: Duration,
    now: Box<dyn Fn() -> Instant + Send + Sync>,
    /// Each name's answer, when it was given, the origin generation it
    /// came from, and whether the route node asked it as itself.
    kept: Mutex<HashMap<String, (Place, Instant, u64, bool)>>,
    asking: AtomicUsize,
    /// The last look at Java's plugins: whether it runs the security
    /// plugin (`None`: it did not say), when, and the origin generation
    /// asked.
    secured: Mutex<Option<(Option<bool>, Instant, u64)>>,
    /// The `cluster_uuid` the last look read as the route node, with the
    /// origin generation asked: read only when Java runs the security plugin.
    uuid: Mutex<Option<(Arc<str>, u64)>>,
    /// Whether a look is in flight: one at a time a node.
    looking: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for Holds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Holds")
            .field("window", &self.window)
            .finish_non_exhaustive()
    }
}

impl Holds {
    /// Answers asked through `ask`, each kept for `window` by `now`.
    pub(crate) fn new(
        ask: Box<dyn Ask>,
        window: Duration,
        now: Box<dyn Fn() -> Instant + Send + Sync>,
    ) -> Self {
        Self {
            ask,
            window,
            now,
            kept: Mutex::default(),
            asking: AtomicUsize::new(0),
            secured: Mutex::new(None),
            uuid: Mutex::new(None),
            looking: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Whether the stock cluster of origin generation `origin` runs the
    /// security plugin, from a look at most `period` old; `None` when Java
    /// did not say, which is kept for one window, or while another look is
    /// in flight: one look at a time, so a burst of creates against a
    /// stock cluster that does not answer holds one request, not each.
    pub(crate) fn secured(&self, origin: u64, period: Duration) -> Option<bool> {
        let now = (self.now)();
        let named = self.cluster_uuid(origin).is_some();
        let last = *self.secured.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((secured, at, from)) = last {
            // A look that did not say, or that found the plugin but not
            // which cluster it is, is looked at again after one window.
            let trusted = match secured {
                Some(false) => period,
                Some(true) if named => period,
                _ => self.window,
            };
            if from == origin && now.saturating_duration_since(at) < trusted {
                return secured;
            }
        }
        if self
            .looking
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return None;
        }
        let secured = self.ask.secured();
        let uuid = if secured == Some(true) {
            self.ask.cluster_uuid().map(|u| (u, origin))
        } else {
            None
        };
        *self.uuid.lock().unwrap_or_else(PoisonError::into_inner) = uuid;
        *self.secured.lock().unwrap_or_else(PoisonError::into_inner) = Some((secured, now, origin));
        self.looking.store(false, Ordering::Release);
        secured
    }

    /// The `cluster_uuid` the last look at origin generation `origin` read,
    /// if it read one.
    pub(crate) fn cluster_uuid(&self, origin: u64) -> Option<Arc<str>> {
        self.uuid
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|(_, from)| *from == origin)
            .map(|(uuid, _)| Arc::clone(uuid))
    }

    /// Where a write to `name` goes, asked of the origin numbered `origin`
    /// with `authorization`, at most `max_asking` questions in flight; an
    /// answer a client's question was given, kept a window, is taken.
    pub(crate) fn place(
        &self,
        name: &str,
        authorization: Option<&str>,
        origin: u64,
        max_asking: usize,
    ) -> Place {
        let now = (self.now)();
        {
            let kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((place, at, from, false)) = kept.get(name)
                && *from == origin
                && now.saturating_duration_since(*at) < self.window
            {
                return place.clone();
            }
        }
        self.ask(name, Asker::Client(authorization), origin, max_asking, now)
    }

    /// As [`Holds::place`], asked as the route node itself, taking a kept
    /// answer only when it too was asked so less than [`FRESH`]
    /// ago: one may have been given to a client's credentials, and
    /// an older one widens the window in which the stock cluster may
    /// create the name unseen. The answer is kept for writes as any other.
    pub(crate) fn place_fresh(&self, name: &str, origin: u64, max_asking: usize) -> Place {
        let now = (self.now)();
        {
            let kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((place, at, from, true)) = kept.get(name)
                && *from == origin
                && now.saturating_duration_since(*at) < FRESH
            {
                return place.clone();
            }
        }
        self.ask(name, Asker::Route, origin, max_asking, now)
    }

    fn ask(
        &self,
        name: &str,
        asker: Asker<'_>,
        origin: u64,
        max_asking: usize,
        now: Instant,
    ) -> Place {
        let asking = self
            .asking
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < max_asking.max(1)).then(|| n.saturating_add(1))
            });
        if asking.is_err() {
            return Place::Busy;
        }
        let says = self.ask.ask(name, asker);
        self.asking.fetch_sub(1, Ordering::AcqRel);
        let place = match says {
            Says::Holds => Place::There,
            Says::Reroutes(pipeline) => {
                oss_obs::info!(
                    "a stock index has a default pipeline that may send documents elsewhere",
                    name = name,
                    pipeline = &*pipeline
                );
                Place::Reroutes(pipeline)
            }
            Says::TooMany => Place::TooMany,
            Says::Lacks => Place::Here,
            Says::Denied(status) => return Place::Denied(status),
            Says::Unsure => return Place::Unknown,
        };
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        if kept.len() >= MAX_KEPT {
            kept.clear();
        }
        // ALLOC: one answer a name asked, at most MAX_KEPT.
        kept.insert(
            name.to_owned(),
            (place.clone(), now, origin, asker == Asker::Route),
        );
        place
    }
}

#[cfg(test)]
#[path = "holds_tests.rs"]
mod tests;
