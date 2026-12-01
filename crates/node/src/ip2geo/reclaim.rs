//! The versions a datasource leaves behind.
//!
//! A refresh swaps the marker to the new version and writes the one it
//! replaced into a `retired` register, with the time. A later refresh, or a
//! call to [`TableStore::reclaim`], deletes the objects of every retired
//! version older than the grace, by keys derived from the marker it kept
//! (the chunk count follows from the range count): no LIST, no timer, and a
//! crash between the swap and the delete only leaves the entry for the next
//! call. The grace is longer than a request holds a table, so a lookup that
//! opened the old version finishes before its objects go.

use oss_blob::SwapOutcome;
use serde_json::{Value, json};

use super::store::check_segment;
use super::{Family, Layout, Marker, StoreError, TableError, TableStore};

/// How long a replaced version is kept, in milliseconds.
pub(super) const GRACE_MILLIS: u64 = 10 * 60 * 1000;

/// The most retired versions one datasource keeps entries for.
const MAX_RETIRED: usize = 16;

/// The longest `retired` register.
const REGISTER_BYTES: usize = 256 * 1024;

/// The wall clock in milliseconds.
pub(super) fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn damaged() -> StoreError {
    StoreError::Table(TableError::Corrupt(
        "the retired versions of a datasource are damaged".into(),
    ))
}

/// A retired version: when it was replaced, and the marker it had.
struct Retired {
    at: u64,
    marker: Marker,
}

impl TableStore {
    fn retired_key(&self, name: &str) -> String {
        // ALLOC: one key.
        format!("{}geospatial/ip2geo/{name}/retired", self.base)
    }

    /// The retired versions and the register's generation (none when it is absent).
    fn read_retired(&self, name: &str) -> Result<(Vec<Retired>, Option<u64>), StoreError> {
        // ALLOC: the register's read buffer, at most 256 KiB.
        let mut buf = vec![0u8; REGISTER_BYTES];
        let Some(read) = self
            .store
            .read_register(&self.retired_key(name), &mut buf)?
        else {
            return Ok((Vec::new(), None));
        };
        let v: Value = serde_json::from_slice(buf.get(..read.len).unwrap_or_default())
            .map_err(|_| damaged())?;
        let list = v
            .get("retired")
            .and_then(Value::as_array)
            .ok_or_else(damaged)?;
        let mut out = Vec::new();
        for entry in list {
            let at = entry
                .get("at")
                .and_then(Value::as_u64)
                .ok_or_else(damaged)?;
            let marker = entry.get("marker").ok_or_else(damaged)?;
            // ALLOC: one marker's text, at most 32 KiB.
            let marker = Marker::decode(marker.to_string().as_bytes())?;
            // ALLOC: one entry a retired version, at most MAX_RETIRED.
            out.push(Retired { at, marker });
        }
        Ok((out, Some(read.generation)))
    }

    /// Writes `list` over the register read at `generation`; an empty list
    /// deletes it.
    fn write_retired(
        &self,
        name: &str,
        list: &[Retired],
        generation: Option<u64>,
    ) -> Result<(), StoreError> {
        let key = self.retired_key(name);
        if list.is_empty() {
            if let Some(g) = generation {
                self.store.delete_register(&key, g)?;
            }
            return Ok(());
        }
        let entries: Vec<Value> = list
            .iter()
            // ALLOC: one entry a retired version, at most MAX_RETIRED.
            .map(|r| json!({"at": r.at, "marker": serde_json::from_slice::<Value>(&r.marker.encode()).unwrap_or(Value::Null)}))
            .collect();
        let value = json!({"retired": entries}).to_string().into_bytes();
        let outcome = match generation {
            None => self.store.create_register(&key, &value)?,
            Some(g) => self.store.swap_register(&key, g, &value)?,
        };
        match outcome {
            SwapOutcome::Applied(_) => Ok(()),
            SwapOutcome::Conflict(_) => Err(StoreError::Conflict),
        }
    }

    /// Records that `old` was replaced at `now`.
    ///
    /// # Errors
    ///
    /// A store failure, damaged entries, or a change that lost to another.
    pub(super) fn retire(&self, name: &str, old: &Marker, now: u64) -> Result<(), StoreError> {
        let (mut list, generation) = self.read_retired(name)?;
        if list.iter().any(|r| r.marker.version == old.version) {
            return Ok(());
        }
        // Past the most entries the oldest is deleted now, grace or not.
        if list.len() >= MAX_RETIRED {
            let oldest = list.remove(0);
            self.delete_version(name, &oldest.marker)?;
        }
        list.push(Retired {
            at: now,
            marker: old.clone(),
        });
        self.write_retired(name, &list, generation)
    }

    /// Deletes the retired versions of `name` that were replaced more than
    /// `grace` before `now`: one GET of the register when none is due, and
    /// one DELETE for each object of a version that is. Answers how many
    /// objects it deleted.
    ///
    /// # Errors
    ///
    /// A name that is not valid, a store failure, damaged entries, or a
    /// change that lost to another. An entry whose objects were not all
    /// deleted stays for the next call.
    pub fn reclaim(&self, name: &str, now: u64, grace: u64) -> Result<u64, StoreError> {
        check_segment(name, "name")?;
        let (list, generation) = self.read_retired(name)?;
        if list.is_empty() {
            return Ok(0);
        }
        let mut deleted = 0u64;
        let mut kept = Vec::new();
        for entry in list {
            if now.saturating_sub(entry.at) > grace {
                deleted = deleted.saturating_add(self.delete_version(name, &entry.marker)?);
            } else {
                // ALLOC: one entry a retired version, at most MAX_RETIRED.
                kept.push(entry);
            }
        }
        if deleted > 0 || kept.is_empty() {
            self.write_retired(name, &kept, generation)?;
        }
        Ok(deleted)
    }

    /// Deletes every object of a version, by the keys its marker implies.
    fn delete_version(&self, name: &str, marker: &Marker) -> Result<u64, StoreError> {
        let mut keys: Vec<String> = Vec::new();
        for (family, dir, ranges) in [
            (Family::V4, "v4", marker.v4_ranges),
            (Family::V6, "v6", marker.v6_ranges),
        ] {
            let layout = Layout {
                family,
                payload: marker.schema.payload_len(),
            };
            let per = layout.records_per_chunk().max(1) as u64;
            for i in 0..ranges.div_ceil(per) {
                // ALLOC: one key a chunk of the version, bytes over 1 MiB.
                keys.push(self.key(name, &marker.version, &format!("{dir}/rec-{i:08}")));
            }
            // ALLOC: one key a family.
            keys.push(self.key(name, &marker.version, &format!("{dir}.idx")));
        }
        for batch in keys.chunks(1000) {
            // ALLOC: one borrowed slice a batch of at most 1000 keys.
            let refs: Vec<&str> = batch.iter().map(String::as_str).collect();
            self.store.delete_many(&refs)?;
        }
        Ok(keys.len() as u64)
    }

    /// Removes a datasource's table: the marker, the version in use and every
    /// retired one. True when it had a marker.
    ///
    /// # Errors
    ///
    /// A name that is not valid, a store failure, or a marker swapped between
    /// the read and the delete.
    pub fn forget(&self, name: &str) -> Result<bool, StoreError> {
        check_segment(name, "name")?;
        let key = self.marker_key(name);
        // ALLOC: the marker's read buffer, at most 32 KiB.
        let mut buf = vec![0u8; 32 * 1024];
        let Some(read) = self.store.read_register(&key, &mut buf)? else {
            // No table in use; versions retired earlier still go.
            self.reclaim(name, u64::MAX, 0)?;
            return Ok(false);
        };
        let current = Marker::decode(buf.get(..read.len).unwrap_or_default())?;
        if !self.store.delete_register(&key, read.generation)? {
            return Err(StoreError::Conflict);
        }
        self.retire(name, &current, 0)?;
        self.reclaim(name, u64::MAX, 0)?;
        Ok(true)
    }
}
