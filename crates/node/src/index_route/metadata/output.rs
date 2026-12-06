//! JSON output buffered under the request memory budget.

use std::io::{self, Write};

use oss_mem::{MemoryBudget, Reservation};
use oss_rest::RestError;
use serde_json::{Map, Value};

use crate::route_util::{descriptor_reads::reserve, refuse};

pub(super) const MAX_BYTES: usize = 4 << 20;

pub(super) struct Json {
    bytes: Vec<u8>,
    held: Reservation,
    limit: usize,
}

impl Json {
    pub(super) fn new(budget: &MemoryBudget) -> Result<Self, RestError> {
        Self::limited(budget, MAX_BYTES)
    }

    pub(super) fn limited(budget: &MemoryBudget, limit: usize) -> Result<Self, RestError> {
        Ok(Self {
            bytes: Vec::new(),
            held: reserve(budget, 0)?,
            limit,
        })
    }

    pub(super) fn push(&mut self, bytes: &[u8]) -> Result<(), RestError> {
        self.write_all(bytes).map_err(|_| exhausted())
    }

    pub(super) fn name(&mut self, name: &str) -> Result<(), RestError> {
        serde_json::to_writer(self, name).map_err(serialization)
    }

    pub(super) fn value(&mut self, value: &Map<String, Value>) -> Result<(), RestError> {
        serde_json::to_writer(self, value).map_err(serialization)
    }

    pub(super) fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl Write for Json {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let length = self.bytes.len().saturating_add(bytes.len());
        if length > self.limit {
            return Err(io::ErrorKind::OutOfMemory.into());
        }
        let before = self.bytes.capacity();
        if length > before {
            let capacity = length.next_power_of_two().max(256);
            // Keep both allocations admitted while the buffer grows.
            self.held
                .try_grow(capacity)
                .map_err(|_| io::ErrorKind::OutOfMemory)?;
            // ALLOC: at most MAX_BYTES, admitted above before each growth.
            self.bytes
                .try_reserve_exact(capacity.saturating_sub(self.bytes.len()))
                .map_err(|_| io::ErrorKind::OutOfMemory)?;
            self.held.shrink(before);
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn exhausted() -> RestError {
    refuse(
        429,
        "circuit_breaking_exception",
        "index metadata response exceeds its request memory budget",
    )
}

fn serialization(error: serde_json::Error) -> RestError {
    if error.io_error_kind() == Some(io::ErrorKind::OutOfMemory) {
        exhausted()
    } else {
        // ALLOC: one serialization diagnostic on the bounded error path.
        refuse(500, "index_lookup_failure", error.to_string())
    }
}
