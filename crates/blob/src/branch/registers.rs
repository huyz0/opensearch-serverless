//! A shadow register is never physically removed. Empty values are whiteouts.
//! This makes conditional create a fence even when the parent read is stale.

use super::*;
use crate::register::ABSENT_GENERATION;

impl BranchStore {
    pub(super) fn register(&self, key: &str) -> bool {
        self.inherits(key)
            && (key.starts_with("indices/")
                || key.starts_with("bucket-open/")
                || (key.starts_with("shards/")
                    && !key.starts_with("shards/templates/")
                    && !key.starts_with("shards/security/"))
                || key.ends_with("/_root")
                || key.ends_with("/manifest")
                || key.ends_with("/_version")
                || key == "cluster/config/settings")
    }

    // The first eight bytes are a generation. Delay them until a ninth
    // byte proves that this is a value rather than a deletion marker.
    pub(super) fn get_register(
        &self,
        key: &str,
        local: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        let mut header = [0; 8];
        let mut filled = 0usize;
        let mut emitted = false;
        let chunk_size = buf.len();
        let result = self.inner.get(local, range, buf, &mut |mut bytes: &[u8]| {
            if filled < header.len() {
                let n = bytes.len().min(header.len().saturating_sub(filled));
                let end = filled.saturating_add(n);
                header[filled..end].copy_from_slice(&bytes[..n]);
                filled = end;
                bytes = &bytes[n..];
            }
            if !bytes.is_empty() {
                if !emitted {
                    emitted = true;
                    for part in header.chunks(chunk_size.max(1)) {
                        sink.accept(part)?;
                    }
                }
                sink.accept(bytes)?;
            }
            Ok(())
        });
        match result {
            Err(BlobError::InvalidRange) if self.inner.head(local)?.is_some_and(|m| m.len == 8) => {
                Err(BlobError::NotFound)
            }
            Err(BlobError::NotFound) if filled == 0 => {
                if key.starts_with("shards/") && !key.starts_with("shards/templates/") {
                    return self.head_bytes(key, range, buf, sink);
                }
                self.inner.get(&self.parent(key)?, range, buf, sink)
            }
            Ok(r) if r.object_len == 8 => Err(BlobError::NotFound),
            Ok(r) if r.object_len < 8 => Err(BlobError::Protocol("short branch register")),
            Ok(r) if !emitted => {
                for part in header[..filled].chunks(chunk_size.max(1)) {
                    sink.accept(part)?;
                }
                Ok(r)
            }
            other => other,
        }
    }

    // The reader opens a head as raw bytes, the writer as a register.
    // Both must agree about activation, owner and the fencing term.
    fn head_bytes(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        let mut bytes = [0u8; 8 + 16 * 1024];
        let read = self
            .read(key, &mut bytes[8..])?
            .ok_or(BlobError::NotFound)?;
        bytes[..8].copy_from_slice(&read.generation.to_be_bytes());
        let full = &bytes[..8usize.saturating_add(read.len)];
        let part = match range {
            ByteRange::Full => full,
            ByteRange::From { start, len } => {
                let start = usize::try_from(start).map_err(|_| BlobError::InvalidRange)?;
                if start >= full.len() {
                    return Err(BlobError::InvalidRange);
                }
                let len = usize::try_from(len).unwrap_or(usize::MAX);
                &full[start..start.saturating_add(len).min(full.len())]
            }
        };
        for chunk in part.chunks(buf.len().max(1)) {
            sink.accept(chunk)?;
        }
        Ok(GetOutcome {
            object_len: full.len() as u64,
            bytes: part.len() as u64,
        })
    }

    pub(super) fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        let local = self.local_key(key)?;
        let read = self.inner.read_register(&local, buf)?;
        if !self.register(key) {
            return Ok(read);
        }
        if let Some(read) = read {
            if read.len == 0 {
                return Ok(None);
            }
            return Ok(Some(read));
        }
        let mut inherited = self.inner.read_register(&self.parent(key)?, buf)?;
        if let Some(read) = &mut inherited {
            read.len = (self.adapt)(self, key, buf, read.len)?;
            if read.len > buf.len() {
                return Err(BlobError::Protocol("adapted register exceeds buffer"));
            }
        }
        self.inherited.remember(
            key,
            inherited
                .as_ref()
                .map_or(ABSENT_GENERATION, |r| r.generation),
            "",
        );
        Ok(inherited)
    }

    fn header(&self, key: &str) -> BlobResult<Option<(u64, u64)>> {
        let mut header = [0u8; 8];
        let mut filled = 0usize;
        let read = self.inner.get(
            key,
            ByteRange::From { start: 0, len: 8 },
            &mut [0; 8],
            &mut |chunk: &[u8]| {
                let end = filled.saturating_add(chunk.len());
                header
                    .get_mut(filled..end)
                    .ok_or(BlobError::Protocol("oversized register prefix"))?
                    .copy_from_slice(chunk);
                filled = end;
                Ok(())
            },
        );
        match read {
            Err(BlobError::NotFound) => Ok(None),
            Ok(meta) if filled == 8 && u64::from_be_bytes(header) != 0 => {
                Ok(Some((u64::from_be_bytes(header), meta.object_len)))
            }
            Ok(_) => Err(BlobError::Protocol("invalid branch register")),
            Err(e) => Err(e),
        }
    }

    pub(super) fn replace(
        &self,
        key: &str,
        expected: u64,
        value: &[u8],
    ) -> BlobResult<SwapOutcome> {
        if !self.register(key) {
            return self
                .inner
                .swap_register(&self.local_key(key)?, expected, value);
        }
        if value.is_empty() {
            return Err(BlobError::InvalidArgument("empty branch register"));
        }
        self.cas(key, expected, value)
    }

    pub(super) fn cas(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        let local = self.local_key(key)?;
        // Once shadowed, the physical key never disappears. Let the
        // underlying store handle local CAS, including an ETag cache miss.
        if expected != ABSENT_GENERATION {
            if self
                .inherited
                .get(key)
                .is_some_and(|v| v.generation == expected)
            {
                return self.install(&local, ABSENT_GENERATION, value);
            }
            match self.inner.swap_register(&local, expected, value)? {
                SwapOutcome::Conflict(Some(ABSENT_GENERATION)) => {}
                SwapOutcome::Conflict(_) => return Ok(SwapOutcome::Conflict(None)),
                applied => return Ok(applied),
            }
        } else if let Some((generation, len)) = self.header(&local)? {
            return if len == 8 {
                self.install(&local, generation, value)
            } else {
                Ok(SwapOutcome::Conflict(Some(generation)))
            };
        }
        let parent = match self.inherited.get(key) {
            Some(known) => known.generation,
            None => self
                .header(&self.parent(key)?)?
                .map_or(ABSENT_GENERATION, |(g, _)| g),
        };
        if parent != expected {
            return Ok(SwapOutcome::Conflict(Some(parent)));
        }
        self.install(&local, ABSENT_GENERATION, value)
    }

    fn install(&self, local: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        match self.inner.swap_register(local, expected, value)? {
            SwapOutcome::Conflict(_) => Ok(SwapOutcome::Conflict(None)),
            applied => Ok(applied),
        }
    }

    pub(super) fn mask(&self, local: &str) -> BlobResult<()> {
        let expected = match self.header(local)? {
            Some((_, 8)) => return Ok(()),
            Some((generation, _)) => generation,
            None => ABSENT_GENERATION,
        };
        match self.inner.swap_register(local, expected, &[])? {
            SwapOutcome::Applied(_) => Ok(()),
            SwapOutcome::Conflict(_) => Err(BlobError::Conflict),
        }
    }
}
