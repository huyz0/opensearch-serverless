//! What a create needs of whoever asks for it: memory to hold its buffers and
//! the identity the request acts as. A request supplies both from itself; an
//! item of a `_bulk` that makes its index supplies them without borrowing the
//! request, whose body the bulk is reading.

use oss_mem::{MemoryBudget, Pool, Reservation};
use oss_rest::{Identity, Request, RestError};

use super::{IndexService, is_create_key, is_pin_key, refusal, unsupported};

/// Where a create reserves the bytes of its scratch buffers.
pub trait Scratch {
    /// Reserves `bytes` more, refused with 429 when the pool cannot hold them.
    ///
    /// # Errors
    ///
    /// The circuit-breaking refusal of a full pool.
    fn reserve(&mut self, bytes: usize) -> Result<(), RestError>;

    /// Gives back `bytes` of what [`Scratch::reserve`] took.
    fn release(&mut self, bytes: usize);
}

impl Scratch for oss_rest::Body<'_> {
    fn reserve(&mut self, bytes: usize) -> Result<(), RestError> {
        oss_rest::Body::reserve(self, bytes)
    }

    fn release(&mut self, bytes: usize) {
        oss_rest::Body::release(self, bytes);
    }
}

/// A reservation held beside a request, from the request-body pool, and given
/// back when it is dropped.
pub struct Detached {
    budget: MemoryBudget,
    held: Option<Reservation>,
}

impl Detached {
    /// Reserves from `budget`'s request-body pool.
    #[must_use]
    pub fn new(budget: MemoryBudget) -> Self {
        Self { budget, held: None }
    }
}

impl Scratch for Detached {
    fn reserve(&mut self, bytes: usize) -> Result<(), RestError> {
        let result = match &mut self.held {
            Some(r) => r.try_grow(bytes),
            None => self
                .budget
                .try_reserve(Pool::RequestBodies, bytes)
                .map(|r| self.held = Some(r)),
        };
        result.map_err(|e| RestError::circuit_breaking(&e, "<http_request>"))
    }

    fn release(&mut self, bytes: usize) {
        if let Some(r) = &mut self.held {
            r.shrink(bytes.min(r.bytes()));
        }
    }
}

/// The memory and identity a create runs with.
pub struct Caller<'a> {
    pub(super) scratch: &'a mut dyn Scratch,
    pub(super) identity: Option<&'a Identity>,
}

impl<'a> Caller<'a> {
    /// A caller reserving from `scratch`, acting as `identity`.
    pub fn new(scratch: &'a mut dyn Scratch, identity: Option<&'a Identity>) -> Self {
        Self { scratch, identity }
    }
}

impl IndexService {
    /// Creates `index` as the request `asked` says: the pins split off, the
    /// templates layered, the settings read. The uuid and the shard count.
    pub(crate) fn create_asked(
        &self,
        req: &mut Request<'_>,
        index: &str,
        asked: oss_coordinator::indices::create::CreateRequest,
    ) -> Result<(String, u32), RestError> {
        let identity = req.identity().cloned();
        let mut caller = Caller::new(req.body(), identity.as_ref());
        self.create_as(&mut caller, index, asked)
    }

    /// As [`IndexService::create_asked`], for a caller that is not a request.
    pub(crate) fn create_as(
        &self,
        caller: &mut Caller<'_>,
        index: &str,
        mut asked: oss_coordinator::indices::create::CreateRequest,
    ) -> Result<(String, u32), RestError> {
        // A setting the node does not read is refused before any request.
        // ALLOC: the non-pin settings of one create, bounded by the body.
        let own: Vec<_> = asked
            .settings
            .iter()
            .filter(|(k, _)| !is_pin_key(k))
            .cloned()
            .collect();
        crate::create_settings::refuse_others(&own, is_create_key)?;
        let pins = self.pinned(caller.identity, &asked.settings)?;
        asked.settings = own;
        if !asked.aliases.is_empty() {
            return Err(unsupported(
                "aliases at create are not supported by this node yet: create the index, then add them",
            ));
        }
        let asked = match &self.templates {
            Some(templates) => {
                let (mut marker, mut doc, held) = self.template_scratch(&mut *caller.scratch)?;
                let applied = templates
                    .apply(index, asked, &mut marker, &mut doc)
                    .map_err(refusal);
                drop((marker, doc));
                caller.scratch.release(held);
                let asked = applied?;
                crate::create_settings::refuse_others(&asked.settings, is_create_key)?;
                asked
            }
            None => asked,
        };
        let shards = asked.shards;
        let uuid = self.build(caller, index, asked, &pins)?;
        self.notify_created(caller, index, &uuid);
        Ok((uuid, shards))
    }
}
