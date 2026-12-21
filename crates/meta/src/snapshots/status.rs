//! Bounded reads of the snapshot records used by the status API.

use oss_blob::{BlobError, MAX_KEY_BYTES};
use oss_format::{
    SnapshotState, SnapshotSummary, looks_like_an_id, snapshot_legacy_key,
    snapshot_marker_prefixes, snapshot_state_key, snapshot_state_key_of_hash,
};

use super::{SnapshotReadError, SnapshotReader};

/// The largest running-status inventory accepted by the read adapter.
pub const MAX_SNAPSHOT_STATUS_CANDIDATES: usize = 256;
const MAX_STATUS_RECORD_INDICES: usize = 1024;

/// A snapshot and the record from which its status is projected.
pub struct SnapshotStatusRecord<'a> {
    /// The validated record bytes in the caller's buffer.
    pub record: &'a [u8],
    /// The identity, indices and timestamps recorded by the capture.
    pub summary: SnapshotSummary,
    /// Whether capture finished according to the register or old record.
    pub finished: bool,
}

impl SnapshotReader {
    /// Visits the record that holds the concrete name, including old snapshots
    /// written before name registers. The released register shadows its old blob.
    /// Costs one GET for a registered name and at most two GETs otherwise.
    ///
    /// # Errors
    ///
    /// A failed read, invalid record, or record that disagrees with its key.
    pub fn snapshot_status<'a>(
        &self,
        repo: &str,
        name: &str,
        buf: &'a mut [u8],
    ) -> Result<Option<SnapshotStatusRecord<'a>>, SnapshotReadError> {
        let key = snapshot_state_key(&self.base, repo, name)?;
        match self.store.read_register(&key, buf) {
            Ok(Some(read)) => {
                let data: &'a [u8] = buf;
                return self.status_register(&key, data.get(..read.len).unwrap_or_default(), None);
            }
            Ok(None) => {}
            Err(BlobError::InvalidArgument(_)) => return Err(SnapshotReadError::TooLarge),
            Err(error) => return Err(error.into()),
        }
        let legacy = snapshot_legacy_key(&self.base, repo, name)?;
        let Some(len) = self.blob(&legacy, buf)? else {
            return Ok(None);
        };
        let record = buf.get(..len).unwrap_or_default();
        let summary = SnapshotSummary::parse_with_index_limit(record, MAX_STATUS_RECORD_INDICES)?;
        if summary.repo != repo || summary.name != name {
            return Err(SnapshotReadError::KeyMismatch);
        }
        let finished = !summary.in_progress();
        Ok(Some(SnapshotStatusRecord {
            record,
            summary,
            finished,
        }))
    }

    /// Scans bounded pages of published markers for captures still in progress.
    /// The visitor receives one record at a time in the same caller-owned buffer.
    /// Return `false` from the visitor to stop before reading another register.
    /// A named repository uses its two marker prefixes. The deployment-wide
    /// form shares the cap across all published markers in one LIST.
    ///
    /// # Errors
    ///
    /// A failed read, a corrupt held capture or an inventory beyond the scan bound.
    pub fn running_snapshot_status(
        &self,
        repo: Option<&str>,
        buf: &mut [u8],
        mut visit: impl FnMut(SnapshotStatusRecord<'_>) -> bool,
    ) -> Result<(), SnapshotReadError> {
        // ALLOC: the marker container and at most two repository prefixes.
        let container = [self.base.as_str(), "snapshots/"].concat();
        let scoped = repo
            .map(|name| snapshot_marker_prefixes(&self.base, name))
            .transpose()?;
        let prefixes = scoped
            .as_ref()
            .map_or([Some(container.as_str()), None], |[old, current]| {
                [Some(old.as_str()), Some(current.as_str())]
            });
        // ALLOC: at most MAX_SNAPSHOT_STATUS_CANDIDATES keys of MAX_KEY_BYTES bytes.
        let mut keys = Vec::new();
        let mut inspected = 0usize;
        for prefix in prefixes.into_iter().flatten() {
            let limit = MAX_SNAPSHOT_STATUS_CANDIDATES
                .saturating_sub(inspected)
                .max(1);
            // LIST: one bounded page per marker prefix on explicit status requests.
            // A single-key scout at the cap checks whether the next prefix is empty.
            let page = self.store.list_prefix(prefix, None, limit, &mut |key, _| {
                inspected = inspected.saturating_add(1);
                if inspected <= MAX_SNAPSHOT_STATUS_CANDIDATES
                    && key.len() <= MAX_KEY_BYTES
                    && let Some(marker) = key.strip_prefix(container.as_str())
                    && !marker.contains('/')
                {
                    // ALLOC: one key, covered by the inventory bound above.
                    keys.push(marker.to_owned());
                }
            })?;
            if page.truncated || inspected > MAX_SNAPSHOT_STATUS_CANDIDATES {
                return Err(SnapshotReadError::TooManyStatusCandidates);
            }
        }
        for marker in keys {
            let Some(found) = self.published_marker(&marker, buf, true)? else {
                continue;
            };
            if repo.is_none_or(|expected| expected == found.summary.repo) && !visit(found) {
                break;
            }
        }
        Ok(())
    }

    /// Visit a page of published snapshot records, including finished captures.
    /// The cursor is the prefix number and exclusive suffix. Each inspected
    /// marker consumes a slot even if it was released or replaced.
    ///
    /// # Errors
    ///
    /// Invalid cursor or size, unreadable inventory, or corrupt live record.
    pub fn snapshot_page(
        &self,
        repo: Option<&str>,
        after: Option<&str>,
        size: usize,
        buf: &mut [u8],
        mut visit: impl FnMut(SnapshotStatusRecord<'_>),
    ) -> Result<Option<String>, SnapshotReadError> {
        let bad = || SnapshotReadError::Blob(BlobError::InvalidArgument("invalid snapshot page"));
        if !(1..=MAX_SNAPSHOT_STATUS_CANDIDATES).contains(&size) {
            return Err(bad());
        }
        let (phase, position) = match after {
            None => (0, None),
            Some("1") if repo.is_some() => (1, None),
            Some(cursor) if cursor.starts_with("0:") => (0, cursor.get(2..)),
            Some(cursor) if cursor.starts_with("1:") && repo.is_some() => (1, cursor.get(2..)),
            _ => return Err(bad()),
        };
        // ALLOC: at most two scoped prefixes, and one page of bounded keys.
        let container = [self.base.as_str(), "snapshots/"].concat();
        let scoped = repo
            .map(|name| snapshot_marker_prefixes(&self.base, name))
            .transpose()?;
        let global = [container.clone()];
        let prefixes = scoped.as_ref().map_or(global.as_slice(), |p| p.as_slice());
        let mut left = size;
        for (part, prefix) in prefixes.iter().enumerate().skip(phase) {
            if left == 0 {
                // ALLOC: one digit identifying the next prefix.
                return Ok(Some(part.to_string()));
            }
            let start = position
                .filter(|_| part == phase)
                .map(|pos| [prefix.as_str(), pos].concat());
            if start.as_ref().is_some_and(|s| s.len() > MAX_KEY_BYTES) {
                return Err(bad());
            }
            // ALLOC: at most size slots across the two prefixes.
            let mut keys = Vec::with_capacity(left);
            // LIST: one bounded inventory page per prefix, never a scan to fill missing rows.
            let page = self
                .store
                .list_prefix(prefix, start.as_deref(), left, &mut |key, _| {
                    // ALLOC: at most left keys of at most MAX_KEY_BYTES each.
                    keys.push(key.to_owned());
                })?;
            left = left.saturating_sub(keys.len());
            for key in &keys {
                let Some(marker) = key.strip_prefix(&container) else {
                    return Err(SnapshotReadError::KeyMismatch);
                };
                if marker.contains('/') {
                    continue;
                }
                if let Some(found) = self.published_marker(marker, buf, false)?
                    && repo.is_none_or(|name| name == found.summary.repo)
                {
                    visit(found);
                }
            }
            if page.truncated {
                let suffix = keys
                    .last()
                    .and_then(|key| key.strip_prefix(prefix))
                    .ok_or_else(bad)?;
                // ALLOC: a phase tag and one bounded key suffix.
                return Ok(Some(format!("{part}:{suffix}")));
            }
        }
        Ok(None)
    }

    /// The compatible-name register must still hold this marker. A legacy
    /// marker has its own record only if the register has never existed.
    fn published_marker<'a>(
        &self,
        marker: &str,
        buf: &'a mut [u8],
        running_only: bool,
    ) -> Result<Option<SnapshotStatusRecord<'a>>, SnapshotReadError> {
        let Some((head, tail)) = marker.split_once('#') else {
            return Ok(None);
        };
        let (key, legacy) = if let Some((hash, generation)) = tail.split_once('#') {
            if !head.strip_prefix("v2-").is_some_and(valid_hash)
                || !valid_hash(hash)
                || !looks_like_an_id(generation)
            {
                return Ok(None);
            }
            (snapshot_state_key_of_hash(&self.base, hash)?, None)
        } else if head.is_empty() || tail.is_empty() {
            return Ok(None);
        } else {
            (
                snapshot_state_key(&self.base, head, tail)?,
                Some((head, tail)),
            )
        };
        if let Some(read) = self.store.read_register(&key, buf)? {
            let data: &'a [u8] = buf;
            return self.status_register(
                &key,
                data.get(..read.len).unwrap_or_default(),
                Some((marker, running_only)),
            );
        }
        let Some((repo, name)) = legacy else {
            return Ok(None);
        };
        let key = snapshot_legacy_key(&self.base, repo, name)?;
        let Some(len) = self.blob(&key, buf)? else {
            return Ok(None);
        };
        let record = buf.get(..len).unwrap_or_default();
        let summary = SnapshotSummary::parse_with_index_limit(record, MAX_STATUS_RECORD_INDICES)?;
        if summary.repo != repo || summary.name != name {
            return Err(SnapshotReadError::KeyMismatch);
        }
        let finished = !summary.in_progress();
        Ok(
            (!running_only || !finished).then_some(SnapshotStatusRecord {
                record,
                summary,
                finished,
            }),
        )
    }

    fn status_register<'a>(
        &self,
        key: &str,
        data: &'a [u8],
        active_marker: Option<(&str, bool)>,
    ) -> Result<Option<SnapshotStatusRecord<'a>>, SnapshotReadError> {
        let SnapshotState::Held {
            marker,
            record,
            finished,
        } = SnapshotState::parse(data)?
        else {
            return Ok(None);
        };
        if active_marker
            .is_some_and(|(listed, running_only)| (running_only && finished) || listed != marker)
        {
            return Ok(None);
        }
        let summary = SnapshotSummary::parse_with_index_limit(record, MAX_STATUS_RECORD_INDICES)?;
        if snapshot_state_key(&self.base, &summary.repo, &summary.name)? != key {
            return Err(SnapshotReadError::KeyMismatch);
        }
        Ok(Some(SnapshotStatusRecord {
            record,
            summary,
            finished,
        }))
    }
}

fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}
