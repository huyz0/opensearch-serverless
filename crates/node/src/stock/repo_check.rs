//! What a member checks when the cluster manager verifies a repository
//! (`docs/specs/stock-repository-verify`): that it reads what the manager
//! wrote, through the reader a snapshot restore uses.
//!
//! Java's `BlobStoreRepository.verify` writes `data-<node id>.dat` beside
//! the manager's `master.dat` and reads it back; a member never writes to a
//! stock repository, so it only reads `tests-<seed>/master.dat` (for a
//! read-only repository, `index.latest`), which is what a restore needs.
//! A repository this member is not set up to read (outside its roots, of a
//! type it does not read) is not checked: a member that never restores
//! from it must not fail its registration.

use oss_blob::{BlobError, BlobStore, ByteRange, RootError};
use oss_stock_cluster_state::customs::repositories::Repository;

use super::super::data_plane::Sources;
use crate::stock_s3::{RepoPlace, SourceRefused, open_source};

/// The most bytes read of `master.dat`: the seed is a base64 UUID of 22.
const SEED_CAP: usize = 64;

/// A member's answer to one verification.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Read what the manager wrote.
    Verified,
    /// Not checked, and why: the member does not read this repository.
    Unchecked(String),
    /// The member is set up to read the repository and cannot: Java's
    /// message, without the `[repository] ` prefix its exception adds.
    Failed(String),
}

/// Checks `repository` for the manager's `seed`, as node `node` (its
/// `{name}{id}`), reading through `sources`: [`plan`], then its read.
#[cfg(test)]
pub(crate) fn check(repository: &Repository, seed: &str, sources: &Sources, node: &str) -> Verdict {
    match plan(repository, seed, sources) {
        Ok(planned) => planned.read(sources, node),
        Err(verdict) => verdict,
    }
}

/// A check that reads the store: what [`plan`] found to read.
pub(crate) struct Planned {
    kind: String,
    location: String,
    bucket: String,
    base_path: String,
    seed: String,
    read_only: bool,
}

/// What can be decided without reading the store: the answer for a
/// repository this member does not read or a token no manager sends, or
/// the read left to do.
pub(crate) fn plan(
    repository: &Repository,
    seed: &str,
    sources: &Sources,
) -> Result<Planned, Verdict> {
    let flag = |key: &str| repository.settings.get(key) == Some("true");
    if repository.crypto.is_some() {
        return Err(unchecked(
            "it is encrypted, which a Rust node does not read",
        ));
    }
    if flag("system_repository") {
        return Err(unchecked(
            "it is a system repository, which the manager writes no test file to",
        ));
    }
    if flag("prefix_mode_verification") {
        return Err(unchecked(
            "its test files sit under hashed prefixes, which a Rust node does not read",
        ));
    }
    let read_only = flag("readonly");
    if !read_only && !token(seed) {
        // ALLOC: one message a refused verification.
        return Err(Verdict::Failed(format!(
            "the verification token [{seed}] is not one a cluster manager sends"
        )));
    }
    let setting = |key: &str| repository.settings.get(key).unwrap_or_default();
    // ALLOC: the repository's place and the seed, once a verification.
    let planned = Planned {
        kind: repository.kind.clone(),
        location: setting("location").to_owned(),
        bucket: setting("bucket").to_owned(),
        base_path: setting("base_path").to_owned(),
        seed: seed.to_owned(),
        read_only,
    };
    match not_ours(&planned.place(), sources) {
        Some(why) => Err(Verdict::Unchecked(why)),
        None => Ok(planned),
    }
}

impl Planned {
    fn place(&self) -> RepoPlace<'_> {
        RepoPlace {
            kind: &self.kind,
            location: &self.location,
            bucket: &self.bucket,
            base_path: &self.base_path,
        }
    }

    /// The store as Java names it in its messages: the `fs` location or
    /// the `s3` bucket, then the key prefix.
    fn shown(&self, prefix: &str) -> String {
        let root = if self.kind == "fs" {
            &self.location
        } else {
            &self.bucket
        };
        // ALLOC: one name a failed verification.
        format!("{}/{prefix}", root.trim_end_matches('/'))
    }

    /// Reads what the manager wrote, as node `node`.
    pub(crate) fn read(&self, sources: &Sources, node: &str) -> Verdict {
        let place = self.place();
        let s3 = sources.s3.as_ref().map(|(s3, own)| (s3, own.as_str()));
        let (store, prefix) = match open_source(&place, &sources.roots, s3) {
            Ok(opened) => opened,
            Err(SourceRefused::Unsupported(why)) => return Verdict::Unchecked(why),
            // ALLOC: one message a failed verification.
            Err(SourceRefused::Bad(why)) => {
                return Verdict::Failed(format!(
                    "the store is not readable on the node [{node}]: {why}"
                ));
            }
        };
        let (seed, shown) = (&self.seed, self.shown(&prefix));
        if self.read_only {
            // ALLOC: one key a verification.
            return match read(&store, &format!("{prefix}index.latest")) {
                Ok(_) | Err(BlobError::NotFound) => Verdict::Verified,
                // ALLOC: one message a failed verification.
                Err(e) => Verdict::Failed(format!(
                    "path {shown} is not accessible on node {node}: {e}"
                )),
            };
        }
        // ALLOC: one key a verification.
        match read(&store, &format!("{prefix}tests-{seed}/master.dat")) {
            Ok(read) if read == seed.as_bytes() => Verdict::Verified,
            // ALLOC: one message a failed verification.
            Ok(read) => Verdict::Failed(format!(
                "Seed read from master.dat was [{}] but expected seed [{seed}]",
                String::from_utf8_lossy(&read)
            )),
            // ALLOC: one message a failed verification.
            Err(BlobError::NotFound) => Verdict::Failed(format!(
                "a file written by cluster-manager to the store [{shown}] cannot be accessed on the node [{node}]. \
                 This might indicate that the store [{shown}] is not shared between this node and the cluster-manager \
                 node or that permissions on the store don't allow reading files written by the cluster-manager node"
            )),
            // ALLOC: one message a failed verification.
            Err(e) => Verdict::Failed(format!("Failed to verify repository: {e}")),
        }
    }
}

fn unchecked(why: &str) -> Verdict {
    // ALLOC: one message a verification not checked.
    Verdict::Unchecked(why.to_owned())
}

/// Whether `seed` is a token the manager writes a test file under: a
/// base64url UUID, never a path.
fn token(seed: &str) -> bool {
    (1..=SEED_CAP).contains(&seed.len())
        && seed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Why this member does not read the repository at `place`, if it does
/// not: a type it does not read, or a place outside its roots. A place
/// under a root that cannot be read (a missing directory, a symlink) is
/// this member's to read, and fails when opened.
fn not_ours(place: &RepoPlace<'_>, sources: &Sources) -> Option<String> {
    let outside = |e: &RootError| {
        matches!(
            e,
            RootError::Outside
                | RootError::NotAbsolute
                | RootError::OwnBucket
                | RootError::BasePath
        )
    };
    let refused = match place.kind {
        "fs" => sources.roots.fs_location(place.location).err(),
        "s3" => match &sources.s3 {
            // ALLOC: one message a verification not checked.
            None => {
                return Some(
                    "this node's store is not S3, so it reads no stock s3 repository".to_owned(),
                );
            }
            Some((s3, own)) => sources
                .roots
                .s3_prefix(place.bucket, place.base_path, &s3.own_bucket, own)
                .err(),
        },
        // ALLOC: one message a verification not checked.
        other => {
            return Some(format!(
                "a Rust node reads stock repositories of type fs or s3, not [{other}]"
            ));
        }
    };
    // ALLOC: one message a verification not checked.
    refused.filter(outside).map(|e| e.to_string())
}

/// The first `SEED_CAP + 1` bytes of `key`: more than the cap is never a
/// seed, so reading past it proves nothing.
fn read(store: &dyn BlobStore, key: &str) -> Result<Vec<u8>, BlobError> {
    let mut buf = [0u8; SEED_CAP + 1];
    // ALLOC: at most SEED_CAP + 1 bytes, once a verification.
    let mut got = Vec::with_capacity(SEED_CAP + 1);
    let range = ByteRange::From {
        start: 0,
        len: (SEED_CAP + 1) as u64,
    };
    match store.get(key, range, &mut buf, &mut |chunk: &[u8]| {
        got.extend_from_slice(chunk);
        Ok(())
    }) {
        Ok(_) => Ok(got),
        // An empty object: no range starts inside it.
        Err(BlobError::InvalidRange) => Ok(got),
        Err(e) => Err(e),
    }
}
