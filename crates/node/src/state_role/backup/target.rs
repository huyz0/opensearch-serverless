//! Where backups live: a store and a key prefix, and the small objects a
//! set is made of.

use std::sync::Arc;

use oss_blob::{BlobError, BlobStore, ByteRange};
use oss_state::backup::{self as sets, Manifest};

/// The largest set manifest or pointer read back.
const MAX_SMALL: usize = 8 << 20;

/// A backup target: a store and the prefix the backup lives under.
#[derive(Clone)]
pub struct Target {
    /// The store.
    pub store: Arc<dyn BlobStore>,
    /// The key prefix, empty or ending in `/`.
    pub prefix: String,
}

impl Target {
    /// The target the settings name: a directory, or a bucket reached with
    /// `credentials`.
    ///
    /// # Errors
    /// The store could not be made.
    pub fn open(
        target: &crate::state_role::settings::backup::Target,
        credentials: oss_blob::Credentials,
    ) -> Result<Self, String> {
        use crate::state_role::settings::backup::Target as Named;
        Ok(match target {
            Named::Fs(location) => Self::new(
                Arc::new(oss_blob::FsStore::new(location).map_err(|e| e.to_string())?),
                "",
            ),
            Named::S3 {
                endpoint,
                bucket,
                region,
                base_path,
            } => Self::new(
                Arc::new(
                    oss_blob::S3Store::new(oss_blob::S3Config::new(
                        endpoint,
                        bucket,
                        region,
                        credentials,
                    ))
                    .map_err(|e| e.to_string())?,
                ),
                base_path,
            ),
        })
    }

    /// A name for the target the settings give, the same on every node
    /// and build given the same settings: a remote export to another target
    /// is refused. A directory target is named by its path: holders upload
    /// to their own directory, so remote exports there need the path shared
    /// by every state node.
    #[must_use]
    pub fn fingerprint(target: &crate::state_role::settings::backup::Target) -> u64 {
        use crate::state_role::settings::backup::Target as Named;
        let parts: Vec<&str> = match target {
            Named::Fs(location) => vec!["fs", location],
            Named::S3 {
                endpoint,
                bucket,
                region,
                base_path,
            } => vec!["s3", endpoint, bucket, region, base_path],
        };
        let mut h = crc32fast::Hasher::new();
        let mut g = crc32fast::Hasher::new_with_initial(0x9e37_79b9);
        for p in parts {
            // Length first, so no two lists of parts read the same.
            for x in [&mut h, &mut g] {
                x.update(&(p.len() as u64).to_le_bytes());
                x.update(p.as_bytes());
            }
        }
        (u64::from(g.finalize()) << 32) | u64::from(h.finalize())
    }

    /// A target under `prefix` (a trailing `/` is added).
    #[must_use]
    pub fn new(store: Arc<dyn BlobStore>, prefix: &str) -> Self {
        let prefix = prefix.trim_matches('/');
        Self {
            store,
            prefix: if prefix.is_empty() {
                String::new()
            } else {
                format!("{prefix}/")
            },
        }
    }

    pub(in crate::state_role) fn key(&self, key: &str) -> String {
        format!("{}{key}", self.prefix)
    }

    /// The newest set's number, 0 when there is none.
    ///
    /// # Errors
    /// The store failed or the pointer does not parse.
    pub fn latest(&self) -> Result<u64, String> {
        match self.small(sets::LATEST_KEY)? {
            None => Ok(0),
            Some(b) => std::str::from_utf8(&b)
                .ok()
                .and_then(|t| t.trim().parse().ok())
                .ok_or_else(|| "the latest pointer does not parse".to_owned()),
        }
    }

    /// Set `seq`, if it exists.
    ///
    /// # Errors
    /// The store failed or the manifest does not parse.
    pub fn set(&self, seq: u64) -> Result<Option<Manifest>, String> {
        let Some(bytes) = self.small(&sets::set_key(seq))? else {
            return Ok(None);
        };
        Manifest::decode(&bytes)
            .filter(|m| m.seq == seq)
            .map(Some)
            .ok_or_else(|| format!("set {seq} does not parse"))
    }

    // A small object read whole, or `None` when absent.
    fn small(&self, key: &str) -> Result<Option<Vec<u8>>, String> {
        let mut out = Vec::new();
        let mut buf = vec![0; 64 << 10];
        let mut sink = |chunk: &[u8]| {
            if out.len().saturating_add(chunk.len()) > MAX_SMALL {
                return Err(BlobError::Stream("a backup manifest past its bound"));
            }
            out.extend_from_slice(chunk);
            Ok(())
        };
        match self
            .store
            .get(&self.key(key), ByteRange::Full, &mut buf, &mut sink)
        {
            Ok(_) => Ok(Some(out)),
            Err(BlobError::NotFound) => Ok(None),
            Err(e) => Err(format!("reading {key}: {e}")),
        }
    }
}
