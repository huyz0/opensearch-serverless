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
    /// for the read and one for each follower manifest a step read.
    pub(super) fn poll_bucket(self: &Arc<Self>, job: &Job, buf: &mut [u8], tuning: &Tuning) {
        let Some(bucket) = job.follow.leader_bucket.as_deref() else {
            return;
        };
        let read = job.copy.read_leader_bucket(bucket, buf);
        self.stream.lock().budget.spend(1, tuning.rate);
        let read = match read {
            Ok(read) => read,
            Err(e) => {
                let outcome = step::failed(e);
                self.settle(&job.follow, job.shard, outcome, Seen::default(), tuning);
                return;
            }
        };
        // The parsed manifest is about the register's size: held while the
        // steps run.
        let mut parsed = Detached::new(self.budget.clone());
        if parsed
            .reserve(read.as_ref().map_or(0, LeaderBucket::bytes))
            .is_err()
        {
            let outcome = Outcome::Passing(step::kind::MEMORY);
            self.settle(&job.follow, job.shard, outcome, job.seen, tuning);
            return;
        }
        let mates = self.stream.lock().table.bucket_mates(&job.follow.follower);
        self.step_member(job, read.as_ref(), buf, tuning);
        for (follow, seen) in mates {
            let mate = Job {
                follow,
                copy: Arc::clone(&job.copy),
                shard: 0,
                seen,
            };
            self.step_member(&mate, read.as_ref(), buf, tuning);
        }
    }

    /// Steps `job` from its member's commit in `read`, none when the bucket
    /// has published nothing.
    fn step_member(
        self: &Arc<Self>,
        job: &Job,
        read: Option<&LeaderBucket>,
        buf: &mut [u8],
        tuning: &Tuning,
    ) {
        let commit = match read.map(|bucket| commit_of(bucket, &job.follow)) {
            None => Ok(None),
            Some(commit) => commit,
        };
        let (outcome, seen, requests) = match commit {
            Ok(commit) => self.poll_from(job, Some(commit), buf),
            Err(e) => (step::failed(e), Seen::default(), 0),
        };
        self.stream.lock().budget.spend(requests, tuning.rate);
        self.settle(&job.follow, job.shard, outcome, seen, tuning);
    }
}

/// `follow`'s leader's commit in `bucket`.
fn commit_of(
    bucket: &LeaderBucket,
    follow: &Follow,
) -> Result<Option<(Vec<u8>, u64)>, RestoreError> {
    let name = follow.leader_bucket.as_deref().unwrap_or_default();
    bucket.commit_of(name, &follow.leader_uuid)
}
