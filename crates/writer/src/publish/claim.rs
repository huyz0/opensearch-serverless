//! A take's claim of a gated shard's register (docs/specs/metadata-on-state
//! AC-51): before its first publish, a writer that took the shard swaps the
//! commit the register holds back in under its own term. The register's
//! compare-and-swap is over the generation alone, so without it a deposed
//! writer's swap over the same generation could still land; after it, that
//! swap loses, and the taker publishes over the next generation. Holders
//! keep the claim as the generation's one claim set, past the cap on
//! writers' sets, so takes repeated while the register cannot be reached
//! never fill a generation.

use lucene_store::Directory;
use oss_blob::SwapOutcome;
use oss_format::{CommitManifest, ManifestEntry, encode_manifest_with_docs};

use super::PublishError;
use super::gate::GateCommit;
use super::own_files::OwnFiles;
use super::publisher::ShardPublisher;
use super::register::{Last, fence};

impl ShardPublisher {
    /// Claims the register for `writer` of `term`: asks the copy gate to
    /// keep the commit the register holds as a claim, then swaps that
    /// commit in under `term` and `writer`, naming no log position. Nothing
    /// with no copy gate, no commit published, or the register already this
    /// writer's in `term` (a claim whose answer was lost). One register
    /// swap a take; a swap lost to another is retried once over what the
    /// register holds then. Returns the generation the claim swapped to.
    ///
    /// # Errors
    ///
    /// [`PublishError::Stale`] or [`PublishError::Foreign`] when a newer
    /// term or another writer holds the register, the gate's refusals, and
    /// the register's failures: a take that cannot claim does not open.
    pub fn claim(
        &mut self,
        dir: &dyn Directory,
        term: u64,
        writer: &str,
    ) -> Result<Option<u64>, PublishError> {
        if !self.has_copy_gate() {
            return Ok(None);
        }
        if !self.gate_ready() {
            return Err(PublishError::CopiesShort);
        }
        for _ in 0..2 {
            let (base, generation, bytes) = match self.read_register_bytes() {
                Ok(read) => read,
                Err(PublishError::Unusable("no commit published")) => return Ok(None),
                Err(e) => return Err(e),
            };
            fence(&base, term, Some(writer))?;
            if base.term == term {
                self.last = Some(base);
                return Ok(None);
            }
            // The claim names the commit the take restored into `dir`, which
            // holds nothing more before the replay. A deposed writer's swap
            // that landed since names files `dir` does not hold: claimed, the
            // taker's first publish would build on files it never had, and
            // its replay's segments could take their names.
            if !restored(dir, &base) {
                self.last = None;
                return Err(PublishError::ClaimMoved);
            }
            let parsed = CommitManifest::parse(&bytes)?;
            let refs: Vec<ManifestEntry<'_>> = base
                .files
                .iter()
                .map(|(name, known)| ManifestEntry {
                    name,
                    location: known.location.clone(),
                    length: known.length,
                })
                // ALLOC: one entry a file of the commit, at most manifest::MAX_FILES.
                .collect();
            let manifest = encode_manifest_with_docs(
                term,
                Some(writer),
                &refs,
                -1,
                parsed.stage_sequence,
                parsed.digest.as_ref(),
                u64::try_from(parsed.docs).ok(),
            )?;
            // Every file is the register's already: the writer's own copy
            // reads none.
            let own = OwnFiles::new(dir, &self.base, std::iter::empty());
            let commit = GateCommit {
                term,
                generation,
                entries: &refs,
                source: Some(&own),
                claim: true,
            };
            match self.swap_commit(&commit, &manifest, None, true) {
                Ok((SwapOutcome::Applied(now), _)) => {
                    self.last = Some(Last {
                        generation: now,
                        term,
                        // ALLOC: the writer's name, once a take.
                        writer: Some(writer.to_owned()),
                        files: base.files,
                        stage_seq: base.stage_seq,
                    });
                    return Ok(Some(now));
                }
                Ok((SwapOutcome::Conflict(_), _)) => self.last = None,
                Err(e) => {
                    self.last = None;
                    return Err(e);
                }
            }
        }
        Err(PublishError::Stale { term, found: None })
    }
}

/// Whether `dir` holds every file of `base`, each at the length the
/// register gives it: the commit the take restored.
fn restored(dir: &dyn Directory, base: &Last) -> bool {
    base.files
        .iter()
        .all(|(name, known)| dir.file_length(name).ok() == Some(known.length))
}
