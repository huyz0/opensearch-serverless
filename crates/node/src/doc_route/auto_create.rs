//! A write to an index that is not there creates it, as stock does while
//! `action.auto_create_index` allows the name: the item that names it makes
//! it from the templates and defaults, then goes on.
//!
//! A write to an index that exists reads nothing here. A miss pays one create,
//! the same one `PUT /{index}` makes. A caller with an identity (security on)
//! auto-creates only when the node's [`Gate`] allows the name: the gate holds
//! the `indices:admin/auto_create` permission, and a node with security on but
//! no gate bound never auto-creates (the miss stays a 404).

use std::sync::{Arc, OnceLock};

use oss_coordinator::auto_create::{LivePolicy, Policy};
use oss_mem::MemoryBudget;
use oss_rest::{Exception, Identity, Request, RestError};

use crate::doc_route::scratch::{Caller, Detached};

/// Whoever makes the index a write named.
pub trait Creator: Send + Sync {
    /// Creates `index` with the templates and defaults a plain create has.
    /// An index that appeared meanwhile is not an error.
    ///
    /// # Errors
    ///
    /// The create's own refusal.
    fn create(&self, caller: &mut Caller<'_>, index: &str) -> Result<(), RestError>;
}

/// Whether a caller with an identity may auto-create a name.
pub trait Gate: Send + Sync {
    /// Whether `identity` may create `index` by writing to it.
    ///
    /// # Errors
    ///
    /// The refusal, as a status and an exception.
    fn allows(&self, identity: &Identity, index: &str) -> Result<(), (u16, Exception)>;
}

/// The setting as it is in force, and the creator once the node has one.
#[derive(Default)]
pub struct AutoCreate {
    /// `action.auto_create_index`.
    pub policy: LivePolicy,
    creator: OnceLock<Arc<dyn Creator>>,
    gate: OnceLock<Arc<dyn Gate>>,
}

impl std::fmt::Debug for AutoCreate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutoCreate")
            .field("policy", &self.policy)
            .field("bound", &self.creator.get().is_some())
            .finish()
    }
}

impl AutoCreate {
    /// Gives the node's creator; the first one stays.
    pub fn bind(&self, creator: Arc<dyn Creator>) {
        let _ = self.creator.set(creator);
    }

    /// Gives the gate a caller with an identity passes; the first one stays.
    pub fn bind_gate(&self, gate: Arc<dyn Gate>) {
        let _ = self.gate.set(gate);
    }

    /// What a write of `req` may create, or none: no name may be created, the
    /// node has no creator, or the caller has an identity.
    pub fn for_request(&self, req: &mut Request<'_>) -> Option<RequestCreate> {
        let policy = self.policy.current();
        if !policy.any() {
            return None;
        }
        // With an identity and no gate bound, nothing is created.
        let identity = match req.identity() {
            Some(identity) => Some((identity.clone(), Arc::clone(self.gate.get()?))),
            None => None,
        };
        Some(RequestCreate {
            identity,
            policy,
            creator: Arc::clone(self.creator.get()?),
            budget: req.body().budget(),
        })
    }
}

/// The names one request may create, and what to create them with.
pub struct RequestCreate {
    identity: Option<(Identity, Arc<dyn Gate>)>,
    policy: Arc<Policy>,
    creator: Arc<dyn Creator>,
    budget: MemoryBudget,
}

impl RequestCreate {
    /// Creates `index` when the policy allows it: whether it did, or the
    /// refusal as a status and an exception.
    pub fn create(&self, index: &str) -> Result<bool, (u16, Exception)> {
        if !self.policy.allows(index) {
            return Ok(false);
        }
        // The gate runs before the creator, so a refused name is never made.
        if let Some((identity, gate)) = &self.identity {
            gate.allows(identity, index)?;
        }
        let mut scratch = Detached::new(self.budget.clone());
        let mut caller = Caller::new(&mut scratch, self.identity.as_ref().map(|(i, _)| i));
        match self.creator.create(&mut caller, index) {
            Ok(()) => Ok(true),
            Err(e) => Err((
                e.status(),
                e.as_exception().cloned().unwrap_or_else(|| {
                    Exception::new("index_create_failure", "the index could not be created")
                }),
            )),
        }
    }
}
