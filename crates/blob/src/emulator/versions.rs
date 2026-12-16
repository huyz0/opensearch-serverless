//! Immutable history for the versioned publication tests.
use super::*;
pub(super) type History = BTreeMap<String, BTreeMap<u64, (Arc<Vec<u8>>, u64)>>;
impl Objects {
    pub(super) fn archive(
        &mut self,
        key: &str,
        writer: Option<&str>,
        old: Option<Arc<Vec<u8>>>,
    ) -> Option<Arc<Vec<u8>>> {
        if writer != Some(TOKEN) {
            return old;
        }
        if let (Some(n), Some(bytes), Some(born)) = (self.tags.get(key), old, self.born.get(key)) {
            // ALLOC: one history entry per version charged against emulator capacity.
            self.history
                .entry(key.to_owned())
                .or_default()
                .insert(*n, (bytes, *born));
        }
        None
    }
}
use crate::versions::{UNSUPPORTED, Version, Versions};
pub(super) const TOKEN: &str = "versioned-journal";
fn version(tag: u64) -> Version {
    // ALLOC: bounded simulated version and quoted ETag.
    Version {
        tag: etag(tag),
        id: tag.to_string(),
    }
}
fn number(id: &str) -> BlobResult<u64> {
    id.parse().map_err(|_| UNSUPPORTED)
}
impl Versions for Emulator {
    fn enabled(&self) -> BlobResult<()> {
        self.attempt(S3Op::Get, || Ok(()))
    }
    fn append(
        &self,
        key: &str,
        expected: Option<&str>,
        body: &mut dyn ChunkSource,
        buf: &mut [u8],
    ) -> BlobResult<Option<Version>> {
        let pre = expected.map_or(Precondition::Absent, Precondition::Matches);
        Ok(self
            .put_if(key, body, buf, Some(pre), Some(TOKEN))?
            .map(version))
    }
    fn read(
        &self,
        key: &str,
        id: Option<&str>,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<(GetOutcome, Version)> {
        check_key(key)?;
        check_buf(buf)?;
        let id = id.map(number).transpose()?;
        self.keys.record(range.op(), key);
        self.attempt(range.op(), || {
            let (bytes, n) = {
                let o = lock(&self.objects);
                let latest = *o.tags.get(key).ok_or(BlobError::NotFound)?;
                let n = id.unwrap_or(latest);
                let bytes = if n == latest {
                    o.map.get(key)
                } else {
                    o.history.get(key).and_then(|m| m.get(&n)).map(|(b, _)| b)
                };
                (bytes.cloned().ok_or(BlobError::NotFound)?, n)
            };
            let (start, end) = span(range, bytes.len())?;
            for part in bytes[start..end].chunks(buf.len()) {
                sink.accept(part)?;
                self.meter.add_bytes_read(part.len() as u64);
            }
            Ok((
                GetOutcome {
                    object_len: bytes.len() as u64,
                    bytes: end.saturating_sub(start) as u64,
                },
                version(n),
            ))
        })
    }
    fn history(&self, key: &str, after: Option<&str>) -> BlobResult<Vec<String>> {
        check_key(key)?;
        let bound = after.map(number).transpose()?.unwrap_or(u64::MAX);
        // LIST: simulate one page of historical version identifiers.
        self.attempt(S3Op::List, || {
            let o = lock(&self.objects);
            let current = o.tags.get(key).filter(|n| **n < bound);
            // ALLOC: at most 128 decimal version IDs.
            Ok(current
                .into_iter()
                .chain(
                    o.history
                        .get(key)
                        .into_iter()
                        .flat_map(|m| m.range(..bound).rev().map(|(k, _)| k)),
                )
                .take(128)
                .map(u64::to_string)
                // ALLOC: at most 128 decimal version IDs.
                .collect())
        })
    }
    fn age(&self, key: &str, id: &str) -> BlobResult<Option<u64>> {
        check_key(key)?;
        let n = number(id)?;
        self.attempt(S3Op::Head, || {
            let o = lock(&self.objects);
            let born = if o.tags.get(key) == Some(&n) {
                o.born.get(key)
            } else {
                o.history.get(key).and_then(|h| h.get(&n)).map(|(_, b)| b)
            };
            Ok(born.map(|b| o.clock.saturating_sub(*b)))
        })
    }
    fn remove(&self, key: &str, id: &str) -> BlobResult<()> {
        check_key(key)?;
        let n = number(id)?;
        self.attempt(S3Op::Delete, || {
            let mut o = lock(&self.objects);
            if o.tags.get(key) == Some(&n) {
                return Err(BlobError::Conflict);
            }
            if let Some((old, _)) = o.history.get_mut(key).and_then(|m| m.remove(&n)) {
                o.stored = o.stored.saturating_sub(old.len() as u64);
            }
            Ok(())
        })
    }
}
