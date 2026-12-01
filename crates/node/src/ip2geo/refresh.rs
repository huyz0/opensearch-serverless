//! Refreshing a datasource: the manifest, the file it names, the CSV in the
//! file, and the version those make, published behind the marker swap.
//!
//! A refresh whose manifest names the version already in use costs the
//! manifest GET and the marker GET and nothing else. Any failure before the
//! swap leaves the version in use as it was, and the spool is removed on
//! every path.

use std::path::Path;

use crate::ml_route::Outbound;

use super::{
    Marker, SourceError, Spool, StoreError, TableStore, UnpackError, download, fetch_manifest,
};

/// What a refresh needs: where to fetch from and where to put things.
pub struct Refresher<'a> {
    /// The node's outbound client.
    pub outbound: &'a Outbound,
    /// The hosts a manifest and its file may be on.
    pub allowed: &'a [String],
    /// The most bytes of file one refresh downloads.
    pub max_download_bytes: u64,
    /// The most bytes of CSV one file unpacks to.
    pub max_csv_bytes: u64,
    /// The directory the downloaded file and its CSV are spooled in.
    pub spool_dir: &'a Path,
    /// Where tables are published.
    pub tables: &'a TableStore,
}

/// What a refresh did.
#[derive(Debug)]
pub enum Refreshed {
    /// The manifest names the version already in use.
    Unchanged(Marker),
    /// A new version was built and is now in use.
    Built(Marker),
}

/// Why a refresh did not complete.
#[derive(Debug)]
pub enum RefreshError {
    /// The manifest or the download.
    Source(SourceError),
    /// The file was not a datasource archive, or did not read to its end.
    Unpack(UnpackError),
    /// The table could not be built or published.
    Store(StoreError),
}

impl std::fmt::Display for RefreshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Source(e) => write!(f, "{e}"),
            Self::Unpack(e) => write!(f, "{e}"),
            Self::Store(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for RefreshError {}

impl Refresher<'_> {
    /// Refreshes datasource `name` from the manifest at `endpoint`.
    ///
    /// # Errors
    ///
    /// A manifest or download that is refused or fails, a file that is not a
    /// datasource archive or whose hash differs, or a table that cannot be
    /// built or published.
    pub fn refresh(&self, name: &str, endpoint: &str) -> Result<Refreshed, RefreshError> {
        let manifest =
            fetch_manifest(self.outbound, self.allowed, endpoint).map_err(RefreshError::Source)?;
        let version = manifest.version();
        if let Some(current) = self.tables.marker(name).map_err(RefreshError::Store)?
            && current.version == version
        {
            return Ok(Refreshed::Unchanged(current));
        }
        let file = download(
            self.outbound,
            self.allowed,
            self.max_download_bytes,
            &manifest,
        )
        .map_err(RefreshError::Source)?;
        let spool =
            Spool::new(file, self.spool_dir, self.max_csv_bytes).map_err(RefreshError::Unpack)?;
        let sized = spool.csv().map_err(RefreshError::Unpack)?;
        let rows = spool.csv().map_err(RefreshError::Unpack)?;
        self.tables
            .publish(name, &version, sized, rows)
            .map(Refreshed::Built)
            .map_err(RefreshError::Store)
    }
}
