//! Where a stock restore reads an `s3` source: this node's own endpoint and
//! credentials, with the source's bucket named by the repository; and the
//! read-only store a stock repository is read from.

use std::sync::Arc;

use oss_blob::{BlobStore, FsStore, ReadOnlyStore, S3Config, S3Store, SourceRoots};

/// The S3 endpoint and credentials a stock restore reads a source bucket
/// with: this node's own, the bucket being the source's.
#[derive(Clone, Debug)]
pub struct SourceS3 {
    /// `http://host:port` or `https://host`.
    pub endpoint: String,
    /// The signing region.
    pub region: String,
    /// The node's own credentials; `Debug` shows neither key.
    pub credentials: oss_blob::Credentials,
    /// This deployment's own bucket, which a source may not overlap.
    pub own_bucket: String,
}

/// Where a stock repository sits, as its type and settings name it.
pub struct RepoPlace<'a> {
    /// `fs` or `s3`.
    pub kind: &'a str,
    /// An `fs` repository's directory.
    pub location: &'a str,
    /// An `s3` repository's bucket.
    pub bucket: &'a str,
    /// An `s3` repository's key prefix.
    pub base_path: &'a str,
}

/// Why a stock repository's store is not opened.
#[derive(Debug)]
pub enum SourceRefused {
    /// This node reads no repository of the kind.
    Unsupported(String),
    /// The repository sits where this node may not read.
    Bad(String),
}

/// The store a stock repository at `place` is read from, read-only and
/// under one of `roots`, and the repository's key prefix in it; an `s3`
/// one is reached with `s3`, this node's own endpoint and credentials and
/// the key prefix of its own data, which a source may not overlap.
///
/// # Errors
///
/// A repository outside `roots`, of another type, or `s3` with no `s3`.
pub fn open_source(
    place: &RepoPlace<'_>,
    roots: &SourceRoots,
    s3: Option<(&SourceS3, &str)>,
) -> Result<(ReadOnlyStore, String), SourceRefused> {
    // ALLOC: error path; one message.
    let bad = |e: &dyn std::fmt::Display| SourceRefused::Bad(e.to_string());
    let store: Arc<dyn BlobStore>;
    let prefix;
    match place.kind {
        "fs" => {
            let path = roots.fs_location(place.location).map_err(|e| bad(&e))?;
            store = Arc::new(FsStore::new(path).map_err(|e| bad(&e))?);
            prefix = String::new();
        }
        "s3" => {
            let Some((s3, own_prefix)) = s3 else {
                return Err(SourceRefused::Unsupported(
                    "this node's store is not S3, so it reads no stock s3 repository".to_owned(),
                ));
            };
            prefix = roots
                .s3_prefix(place.bucket, place.base_path, &s3.own_bucket, own_prefix)
                .map_err(|e| bad(&e))?;
            let config = S3Config::new(
                &s3.endpoint,
                place.bucket,
                &s3.region,
                s3.credentials.clone(),
            );
            store = Arc::new(S3Store::new(config).map_err(|e| bad(&e))?);
        }
        _ => {
            return Err(SourceRefused::Unsupported(
                "a stock repository is type fs or s3".to_owned(),
            ));
        }
    }
    Ok((ReadOnlyStore::new(store), prefix))
}
