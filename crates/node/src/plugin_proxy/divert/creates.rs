//! No index or alias is created here under a name the stock cluster holds:
//! while an upstream is set, the catalog asks Java before each create, so a
//! local create never shadows a Java index (ADR 0218 section 9; the slice 2
//! decision in `docs/specs/unlisted-indices`).
//!
//! While Java runs the security plugin a serverless index is created only by
//! a route node that serves beside it (AC-38: its guard on, reading the
//! stock cluster's mirror, asking as itself the cluster the mirror pins);
//! otherwise the create is refused and the reason logged. Whether Java runs
//! it is looked up as the route node (`GET /_nodes/_local/plugins`, a `401`
//! or `403` counting as the plugin) at the first create after
//! `serverless.stock.security_check_seconds`.
//!
//! The check sits at the catalog's create, so it covers an explicit create,
//! an auto-create by a write or a bulk item, an alias create and every
//! derived target. Java's `200` refuses the create; its `404` lets it go
//! on; anything else, or no answer, refuses it as unavailable. A dot name
//! is always this cluster's and is not asked. A create asks afresh, one
//! request to Java and none to the object store, taking only an answer
//! asked with no credentials within a second (so the early and the last
//! check of one create ask once): an answer the divert keeps a window may
//! have been given to one client's credentials, and would stretch the
//! window in which Java may create the name unseen.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use oss_meta::{CreateCheck, MetaError};

use super::Upstream;
use super::holds::Place;

/// The check a route node's catalog asks before it creates a name.
pub(crate) struct NotHeldThere {
    upstream: Arc<Upstream>,
}

impl NotHeldThere {
    /// The check of `upstream`'s stock cluster.
    pub(crate) fn new(upstream: Arc<Upstream>) -> Self {
        Self { upstream }
    }
}

impl CreateCheck for NotHeldThere {
    fn check(&self, name: &str) -> Result<(), MetaError> {
        if !self.upstream.on.load(Ordering::Relaxed) || name.starts_with('.') {
            return Ok(());
        }
        let Some(holds) = self.upstream.holds.get() else {
            return Err(unavailable(name));
        };
        let origin = self.upstream.generation.load(Ordering::Acquire);
        let period = Duration::from_secs(self.upstream.security_check.load(Ordering::Relaxed));
        match holds.secured(origin, period) {
            Some(false) => {}
            // ALLOC: error path; one message.
            Some(true) => {
                if self.upstream.unserved_logged(origin) {
                    return Err(MetaError::Refused {
                        status: 400,
                        kind: "illegal_argument_exception",
                        reason: format!(
                            "the stock cluster runs the security plugin and this route node is not set up to serve beside it; [{name}] is not created"
                        ),
                    });
                }
            }
            None => return Err(unavailable(name)),
        }
        let most = self.upstream.max_forwards.load(Ordering::Relaxed);
        match holds.place_fresh(name, origin, most) {
            Place::Here => Ok(()),
            // ALLOC: error path; one message.
            Place::There | Place::Reroutes(_) | Place::TooMany => Err(MetaError::Refused {
                status: 400,
                kind: "resource_already_exists_exception",
                reason: format!(
                    "index [{name}] is held by the stock cluster; it is not created here"
                ),
            }),
            Place::Busy => Err(MetaError::Refused {
                status: 429,
                kind: "rejected_execution_exception",
                reason: "more names are being asked of the stock cluster than serverless.stock.max_forwards allows".to_owned(),
            }),
            Place::Denied(_) | Place::Unknown => Err(unavailable(name)),
        }
    }
}

fn unavailable(name: &str) -> MetaError {
    // ALLOC: error path; one message.
    MetaError::Refused {
        status: 503,
        kind: "stock_forward_unavailable_exception",
        reason: format!(
            "the stock cluster did not say whether it holds [{name}], so it is not created here; retry"
        ),
    }
}

#[cfg(test)]
#[path = "creates_tests.rs"]
mod tests;
