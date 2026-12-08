//! Where a node keeps its blobs.

use std::path::PathBuf;

/// Where a node keeps its blobs.
#[derive(Clone, PartialEq, Eq)]
pub enum StoreChoice {
    /// A directory on this host.
    Fs {
        /// The directory.
        root: PathBuf,
    },
    /// An S3 bucket.
    S3 {
        /// `http://host:port` or `https://host`.
        endpoint: String,
        /// The bucket.
        bucket: String,
        /// The signing region.
        region: String,
        /// The access key id.
        access_key: String,
        /// The secret; never printed.
        secret_key: String,
    },
}

impl StoreChoice {
    /// The `OSS_STORE` value for this choice, which is its provider's name.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Fs { .. } => "fs",
            Self::S3 { .. } => "s3",
        }
    }

    /// The store `OSS_STORE` names, with the variables it needs.
    ///
    /// # Errors
    ///
    /// A message naming a store that is neither, or a variable it needs that is missing.
    pub(super) fn read(required: &impl Fn(&str) -> Result<String, String>) -> Result<Self, String> {
        Ok(match required("OSS_STORE")?.as_str() {
            "fs" => Self::Fs {
                root: PathBuf::from(required("OSS_FS_ROOT")?),
            },
            "s3" => Self::S3 {
                endpoint: required("OSS_S3_ENDPOINT")?,
                bucket: required("OSS_S3_BUCKET")?,
                region: required("OSS_S3_REGION")?,
                access_key: required("OSS_S3_ACCESS_KEY")?,
                secret_key: required("OSS_S3_SECRET_KEY")?,
            },
            // ALLOC: error path; one message.
            other => return Err(format!("OSS_STORE is [{other}], not fs or s3")),
        })
    }
}
