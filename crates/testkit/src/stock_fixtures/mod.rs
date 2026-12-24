//! Reading the transport fixtures `scripts/stock-rig` records from a real
//! stock OpenSearch cluster.
//!
//! A recording is a directory holding `manifest.tsv` (one row per saved
//! frame), `frames/` (each frame whole, fixed header included, as the wire
//! carried it), `cluster-state/` (`GET _cluster/state` snapshots taken during
//! the run) and `rest/` (each REST call the run made, with its answer).
//! Recordings committed to the repository live under
//! `fixtures/stock-<version>/<name>/`; [`FixtureSet::recorded`] opens one.
//!
//! ```no_run
//! use oss_testkit::stock_fixtures::{FixtureSet, Kind};
//!
//! let set = FixtureSet::recorded("3.10.0", "three-nodes").unwrap();
//! for request in set.frames("indices:data/write/bulk[s]", Kind::Request) {
//!     let bytes = set.bytes(request).unwrap();
//!     let answer = set.response_to(request);
//!     # let _ = (bytes, answer);
//! }
//! ```

// Whole-file reads: a test decodes a frame or a manifest whole anyway, and
// this module is test-only, never on a request path.
#![allow(clippy::disallowed_methods)]

mod manifest;

use std::io;
use std::path::{Path, PathBuf};

pub use manifest::{Direction, Entry, Kind};

/// One recording: its manifest, read whole, and the directory its frames are in.
#[derive(Debug, Clone)]
pub struct FixtureSet {
    dir: PathBuf,
    entries: Vec<Entry>,
}

impl FixtureSet {
    /// Opens the recording in `dir`.
    ///
    /// # Errors
    ///
    /// When `manifest.tsv` cannot be read, or a row of it is malformed
    /// ([`io::ErrorKind::InvalidData`], naming the line).
    pub fn open(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        let text = std::fs::read_to_string(dir.join("manifest.tsv"))?;
        let entries = manifest::parse(&text)?;
        Ok(Self { dir, entries })
    }

    /// Opens the committed recording `name` of stock version `version`:
    /// `fixtures/stock-<version>/<name>` at the workspace root.
    ///
    /// # Errors
    ///
    /// As [`FixtureSet::open`].
    pub fn recorded(version: &str, name: &str) -> io::Result<Self> {
        Self::open(recorded_root(version).join(name))
    }

    /// The recording's directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Every saved frame, in the order the recorder saw them.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The saved frames of `action` that are of `kind`, in order.
    pub fn frames<'a>(&'a self, action: &'a str, kind: Kind) -> impl Iterator<Item = &'a Entry> {
        self.entries
            .iter()
            .filter(move |e| e.kind == kind && e.action == action)
    }

    /// The response (or error) answering `request`: the first one after it
    /// on the same connection, with the same request id, sent the other way.
    /// None when `request` is not one of this recording's entries.
    pub fn response_to(&self, request: &Entry) -> Option<&Entry> {
        let at = self.entries.iter().position(|e| e == request)?;
        self.entries.iter().skip(at).find(|e| {
            e.kind != Kind::Request
                && e.conn == request.conn
                && e.request_id == request.request_id
                && e.direction != request.direction
        })
    }

    /// The bytes of one frame, checked against the length the manifest gives.
    ///
    /// # Errors
    ///
    /// When the file cannot be read, or its length is not the manifest's
    /// ([`io::ErrorKind::InvalidData`]).
    pub fn bytes(&self, entry: &Entry) -> io::Result<Vec<u8>> {
        let bytes = std::fs::read(self.dir.join(&entry.file))?;
        if bytes.len() != entry.bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{}: {} bytes, the manifest says {}",
                    entry.file,
                    bytes.len(),
                    entry.bytes
                ),
            ));
        }
        Ok(bytes)
    }

    /// The `GET _cluster/state` JSON the run saved as `name`
    /// (`cluster-state/<name>.json`).
    ///
    /// # Errors
    ///
    /// When the file cannot be read.
    pub fn cluster_state_json(&self, name: &str) -> io::Result<String> {
        std::fs::read_to_string(self.dir.join("cluster-state").join(format!("{name}.json")))
    }
}

/// `fixtures/stock-<version>` at the workspace root.
pub fn recorded_root(version: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(format!("stock-{version}"))
}

#[cfg(test)]
mod tests;
