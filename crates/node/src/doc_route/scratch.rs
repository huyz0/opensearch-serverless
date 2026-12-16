//! What a create needs of whoever asks for it: memory to hold its buffers and
//! the identity the request acts as. A request supplies both from itself; an
//! item of a `_bulk` that makes its index supplies them without borrowing the
//! request, whose body the bulk is reading.

use oss_mem::{MemoryBudget, Pool, Reservation};
use oss_rest::{Identity, RestError};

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
#[cfg_attr(not(feature = "coordinator"), allow(dead_code))]
pub struct Caller<'a> {
    pub(crate) scratch: &'a mut dyn Scratch,
    pub(crate) identity: Option<&'a Identity>,
}

impl<'a> Caller<'a> {
    /// A caller reserving from `scratch`, acting as `identity`.
    pub fn new(scratch: &'a mut dyn Scratch, identity: Option<&'a Identity>) -> Self {
        Self { scratch, identity }
    }
}
