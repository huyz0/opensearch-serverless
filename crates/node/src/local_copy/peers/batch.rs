//! The copier's asks of peers: the copiers over one batch's peers, and
//! the copy of one extent from them.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use oss_blob::copy::{Blob, CopyReport};
use oss_blob::{BlobError, BlobResult, BlobStore, FsStore, RelayCopier, ShardCopier};

use super::watched::{Blame, Watched};
use super::{FAILED_FOR, MAX_ASKED, NoPeer, PeerReads, SLOW_FOR};

/// The copiers over one batch's peers, built once a batch.
pub(in crate::local_copy) struct BatchPeers {
    peers: Vec<(String, Arc<Watched>, RelayCopier)>,
}

impl BatchPeers {
    /// Whether any peer is asked in this batch.
    pub(in crate::local_copy) fn any(&self) -> bool {
        !self.peers.is_empty()
    }
}

impl PeerReads {
    /// The copiers over the peers to ask for `shard`'s batch.
    pub(in crate::local_copy) fn batch(&self, shard: &str) -> BatchPeers {
        let (Some(source), Some((pace, extents))) = (self.source.get(), self.parts.get()) else {
            // ALLOC: none.
            return BatchPeers { peers: Vec::new() };
        };
        let found = source.peers(shard);
        if !matches!(found, Err(NoPeer::Off)) {
            self.on.store(true, Ordering::Relaxed);
        }
        let counter = match &found {
            Ok(_) | Err(NoPeer::Off) => None,
            Err(NoPeer::NoZone) => Some(&self.no_zone),
            Err(NoPeer::OtherZone) => Some(&self.other_zone),
            Err(NoPeer::Unknown) => Some(&self.no_candidate),
        };
        if let Some(counter) = counter {
            counter.fetch_add(1, Ordering::Relaxed);
        }
        let peers = found
            .unwrap_or_default()
            .into_iter()
            .map(|p| {
                let watched = Arc::new(Watched::new(p.store));
                let copier =
                    RelayCopier::new(Arc::clone(&watched) as Arc<dyn BlobStore>, Arc::clone(pace))
                        .with_extents(Arc::clone(extents));
                (p.id, watched, copier)
            })
            .collect();
        BatchPeers { peers }
    }

    /// Copies `blob` of `shard` from at most [`MAX_ASKED`] peers not
    /// missed lately; `None` when no peer copied it (S3 next). For a shard
    /// on node disks (`every`) each peer is asked, those missed lately
    /// last. An error not of the peer's making (no room, the local disk)
    /// ends the asks: S3 would meet it too.
    pub(in crate::local_copy) fn copy(
        &self,
        (batch, every): (&BatchPeers, bool),
        shard: &str,
        blob: Blob<'_>,
        (into, buf): (&FsStore, &mut [u8]),
    ) -> Option<BlobResult<CopyReport>> {
        let mut asked = 0usize;
        let now = Instant::now();
        // Which peers missed lately, taken before any is asked: a peer that
        // misses now is not asked again in the cooled pass.
        // ALLOC: one flag a peer, at most the candidates.
        let cooled: Vec<bool> = batch
            .peers
            .iter()
            .map(|(id, _, _)| self.missed(id, shard, now))
            .collect();
        let pass = |late: bool| {
            batch
                .peers
                .iter()
                .zip(cooled.iter())
                .filter(move |(_, c)| **c == late)
                .map(|(peer, _)| peer)
        };
        let cooled_pass = pass(true).filter(|_| every);
        for (id, watched, copier) in pass(false).chain(cooled_pass) {
            if asked >= MAX_ASKED && !every {
                break;
            }
            watched.arm(blob.len);
            let copied = copier.copy(&[blob], into, buf);
            let blame = watched.blame();
            if blame != Blame::Untouched {
                asked = asked.saturating_add(1);
                self.asked.fetch_add(1, Ordering::Relaxed);
            }
            match (copied, blame) {
                (Ok(report), blame) => {
                    if report.copied > 0 {
                        self.extents.fetch_add(1, Ordering::Relaxed);
                        self.bytes.fetch_add(report.bytes, Ordering::Relaxed);
                    }
                    if blame == Blame::Slow {
                        self.slow.fetch_add(1, Ordering::Relaxed);
                        self.note(id, None, SLOW_FOR);
                    }
                    return Some(Ok(report));
                }
                // Bytes that failed their checksum are the peer's, whatever
                // the watch saw: the check fails a chunk it accepted, or the
                // run once the GET answered. Refused before any read (a
                // file too short to have a footer), S3 would refuse it too.
                (Err(BlobError::Corrupt(_)), blame) if blame != Blame::Untouched => {
                    self.corrupt.fetch_add(1, Ordering::Relaxed);
                    self.note(id, None, FAILED_FOR);
                }
                (Err(e), Blame::Untouched | Blame::Local | Blame::Answered) => {
                    return Some(Err(e));
                }
                (Err(_), Blame::Slow) => {
                    self.slow.fetch_add(1, Ordering::Relaxed);
                    self.note(id, None, SLOW_FOR);
                }
                (Err(e), Blame::Peer) => self.miss(id, shard, &e),
            }
        }
        None
    }
}
