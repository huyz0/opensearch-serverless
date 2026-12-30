//! A poll of a follow whose leader is a member of a shared bucket
//! (docs/specs/replication AC-22): the bucket's manifest holds every
//! member's commit, so one read of it steps each follow this node holds of
//! the bucket. A member whose commit is the one its follow last saw costs
//! nothing more, however often the other members publish.

use std::sync::Arc;

use oss_meta::{LeaderBucket, RestoreError, Seen};

use super::super::ReplicationService;
use super::super::settings::Tuning;
use super::step::{self, Job, Outcome};
use crate::doc_route::scratch::{Detached, Scratch};
use crate::writer::migrate::follow::Follow;

impl ReplicationService {
    /// Reads `job`'s leader bucket once and steps `job` and every other
    /// follow held of that bucket from it, charging the budget one request
    /// for the read and one for each follower manifest a step read. A mate
    /// whose member moved steps only while the budget allows; the rest
    /// cost nothing and are stepped whatever it holds.
    pub(super) fn poll_bucket(self: &Arc<Self>, job: &Job, buf: &mut [u8], tuning: &Tuning) {
        let Some(bucket) = job.follow.leader_bucket.as_deref() else {
            return;
        };
        let read = job.copy.read_leader_bucket(bucket, buf);
        self.stream.lock().budget.spend(1, tuning.rate);
        let read = match read {
            Ok(read) => read,
            // Only this follow backs off: each mate reads for itself when
            // it comes due, as it would with no mates.
            Err(e) => {
                let outcome = step::failed(e);
                self.settle(&job.follow, job.shard, outcome, Seen::default(), tuning);
                return;
            }
        };
        // The register's bytes, a compressed body decompressed once, are
        // kept for every step while each step reads its follower manifest
        // into `buf`: reserved before they are made.
        let bytes = read.map(|(len, generation)| (buf.get(..len).unwrap_or_default(), generation));
        let mut kept = Detached::new(self.budget.clone());
        let need = bytes.map_or(0, |(b, _)| LeaderBucket::kept_length(b));
        if kept.reserve(need).is_err() {
            let outcome = Outcome::Passing(step::kind::MEMORY);
            self.settle(&job.follow, job.shard, outcome, job.seen, tuning);
            return;
        }
        let read = match bytes
            .map(|(b, generation)| LeaderBucket::of(b, generation))
            .transpose()
        {
            Ok(read) => read,
            Err(e) => {
                let outcome = step::failed(e);
                self.settle(&job.follow, job.shard, outcome, Seen::default(), tuning);
                return;
            }
        };
        let now = crate::clock::now_millis();
        let mates = self
            .stream
            .lock()
            .table
            .bucket_mates(&job.follow.follower, now);
        let commit = member(read.as_ref(), &job.follow);
        self.step_member(job, commit, buf, tuning);
        for (follow, seen) in mates {
            let commit = member(read.as_ref(), &follow);
            let budget = || {
                let now = crate::clock::now_millis();
                self.stream.lock().budget.may_poll(now, tuning.rate)
            };
            if !may_step(&commit, &seen, budget) {
                continue;
            }
            let mate = Job {
                follow,
                copy: Arc::clone(&job.copy),
                shard: 0,
                seen,
            };
            self.step_member(&mate, commit, buf, tuning);
        }
    }

    /// Steps `job` from its member's `commit`.
    fn step_member(
        self: &Arc<Self>,
        job: &Job,
        commit: Result<Option<(Vec<u8>, u64)>, RestoreError>,
        buf: &mut [u8],
        tuning: &Tuning,
    ) {
        let (outcome, seen, requests) = match commit {
            Ok(commit) => self.poll_from(job, Some(commit), buf),
            Err(e) => (step::failed(e), Seen::default(), 0),
        };
        self.stream.lock().budget.spend(requests, tuning.rate);
        self.settle(&job.follow, job.shard, outcome, seen, tuning);
    }
}

/// Whether a mate with `commit`, whose last step saw `seen`, steps now: one
/// that reads nothing more always does; one whose member moved, and so
/// reads its follower manifest, only while `budget` allows.
fn may_step(
    commit: &Result<Option<(Vec<u8>, u64)>, RestoreError>,
    seen: &Seen,
    budget: impl FnOnce() -> bool,
) -> bool {
    let moved = matches!(commit, Ok(Some((c, _))) if !seen.unchanged(c));
    !moved || budget()
}

/// `follow`'s leader's commit in `read`, none when the bucket has published
/// nothing.
fn member(
    read: Option<&LeaderBucket>,
    follow: &Follow,
) -> Result<Option<(Vec<u8>, u64)>, RestoreError> {
    let Some(bucket) = read else {
        return Ok(None);
    };
    let name = follow.leader_bucket.as_deref().unwrap_or_default();
    bucket.commit_of(name, &follow.leader_uuid)
}

#[cfg(test)]
mod tests {
    use oss_meta::{RestoreError, Seen};

    use super::may_step;

    #[test]
    fn only_a_mate_whose_member_moved_waits_for_the_budget() {
        let never = || -> bool { panic!("asked the budget") };
        let fresh = Seen::default();
        // Nothing to read past the bucket: no commit, or an error.
        assert!(may_step(&Ok(None), &fresh, never));
        let refused = Err(RestoreError::Unsupported("not a member"));
        assert!(may_step(&refused, &fresh, never));
        // A commit this follow has not seen reads its follower manifest.
        let moved = Ok(Some((b"commit".to_vec(), 1)));
        assert!(may_step(&moved, &fresh, || true));
        assert!(!may_step(&moved, &fresh, || false));
    }
}
