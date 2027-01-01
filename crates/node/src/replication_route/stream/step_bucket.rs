//! A poll of a follow whose leader is a member of a shared bucket
//! (docs/specs/replication AC-22): the bucket's manifest holds every
//! member's commit, so one read of it steps each follow this node holds of
//! the bucket. A member whose commit is the one its follow last saw costs
//! nothing more, however often the other members publish. Where the
//! bucket's poller answers (AC-23), its answer stands in for the read.

use std::sync::Arc;

use oss_meta::{LeaderBucket, RestoreError, Seen};

use super::super::ReplicationService;
use super::super::settings::Tuning;
use super::held::{Came, Table};
use super::pull::{Found, Pull};
use super::step::{self, Job, Outcome};
use crate::doc_route::scratch::{Detached, Scratch};
use crate::writer::migrate::follow::Follow;

impl ReplicationService {
    /// Asks the bucket's poller for `job`'s leader bucket, or reads it once
    /// here, and steps `job` and every other follow held of that bucket
    /// from the answer, charging the budget one request for a read here and
    /// one for each follower manifest a step read.
    pub(super) fn poll_bucket(self: &Arc<Self>, job: &Job, buf: &mut [u8], tuning: &Tuning) {
        let Some(bucket) = job.follow.leader_bucket.as_deref() else {
            return;
        };
        let now = crate::clock::now_millis();
        let mates = self
            .stream
            .lock()
            .table
            .bucket_mates(&job.follow.follower, now);
        // The bucket's poller answers from its own read when it can.
        let (pull, requests) = self.pull(job, &mates, tuning.leader_poller);
        let next = {
            let mut inner = self.stream.lock();
            if requests > 0 {
                inner.budget.spend(requests, tuning.rate);
            }
            after_pull(
                &mut inner.table,
                pull,
                (&job.follow.follower, job.shard),
                now,
            )
        };
        match next {
            Next::AskAgain => return,
            Next::Step(pulled) => {
                self.step_bucket(job, mates, (buf, tuning), |follow| {
                    pulled.of(&follow.leader_uuid)
                });
                return;
            }
            Next::ReadHere(Some(busy)) => {
                self.role.migration_nudges().note_leader_fallback(busy);
            }
            Next::ReadHere(None) => {}
        }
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
        self.step_bucket(job, mates, (buf, tuning), |follow| {
            Found::Commit(member(read.as_ref(), follow))
        });
    }

    /// Steps `job` and each of its `mates` from what `found` says of its
    /// member. A mate whose member moved steps only while the budget
    /// allows; the rest cost nothing and are stepped whatever it holds.
    fn step_bucket(
        self: &Arc<Self>,
        job: &Job,
        mates: Vec<(Arc<Follow>, Seen)>,
        (buf, tuning): (&mut [u8], &Tuning),
        found: impl Fn(&Follow) -> Found,
    ) {
        self.step_found(job, found(&job.follow), buf, tuning);
        for (follow, seen) in mates {
            let found = found(&follow);
            let budget = || {
                let now = crate::clock::now_millis();
                self.stream.lock().budget.may_poll(now, tuning.rate)
            };
            if let Found::Commit(commit) = &found
                && !may_step(commit, &seen, budget)
            {
                continue;
            }
            let mate = Job {
                follow,
                copy: Arc::clone(&job.copy),
                shard: 0,
                seen,
            };
            self.step_found(&mate, found, buf, tuning);
        }
    }

    /// Steps `job` from `found`: a member the poller found unchanged since
    /// the step before is idle, read no further.
    fn step_found(self: &Arc<Self>, job: &Job, found: Found, buf: &mut [u8], tuning: &Tuning) {
        match found {
            Found::Unchanged => {
                let outcome = Outcome::Came(Came::Idle);
                self.settle(&job.follow, job.shard, outcome, job.seen, tuning);
            }
            Found::Commit(commit) => self.step_member(job, commit, buf, tuning),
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

/// What a poll of a leader bucket does after its pull.
#[derive(Debug)]
enum Next {
    /// The poller was busy reading: the shard is back in the queue a pause
    /// later, and the worker polls others meanwhile.
    AskAgain,
    /// The poller's answer steps the follow and its mates.
    Step(super::pull::Pulled),
    /// The node reads the bucket itself, counted as a read after asking
    /// its poller, busy or not, when it asked one.
    ReadHere(Option<bool>),
}

/// What comes after `pull` for `shard` of `follower` at `now`: a busy
/// answer puts the shard back in `table` until its tries run out.
fn after_pull(table: &mut Table, pull: Pull, (follower, shard): (&str, u32), now: u64) -> Next {
    match pull {
        Pull::Answered(pulled) => Next::Step(pulled),
        Pull::Busy if table.busy_again((follower, shard), now) => Next::AskAgain,
        Pull::Busy => Next::ReadHere(Some(true)),
        Pull::ReadHere { asked: true } => Next::ReadHere(Some(false)),
        Pull::ReadHere { asked: false } => Next::ReadHere(None),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use oss_meta::{RestoreError, Seen};
    use oss_transport::actions::leader_poll::LeaderPollResponse;

    use super::super::held::{BUSY_TRIES, Table};
    use super::super::pull::{Pull, Pulled};
    use super::{Next, after_pull, may_step};
    use crate::writer::migrate::follow::{Follow, State};

    fn follow() -> Arc<Follow> {
        Arc::new(Follow {
            follower: "copy".to_owned(),
            follower_uuid: "copy-uuid".to_owned(),
            leader_alias: "east".to_owned(),
            leader_index: "logs".to_owned(),
            leader_uuid: "logs-uuid".to_owned(),
            leader_bucket: Some("b1".to_owned()),
            shards: 1,
            state: State::Syncing,
            reason: None,
            reason_kind: None,
            epoch: 0,
            started_millis: 7,
            node: None,
            ephemeral: None,
            claimed_millis: None,
        })
    }

    #[test]
    fn a_busy_poller_is_asked_again_until_the_tries_run_out_then_read_here_and_counted() {
        let mut t = Table::default();
        t.hold(follow(), 1, 3, 0);
        assert_eq!(t.pop_due(0), Some(("copy".to_owned(), 0)));
        let key = ("copy", 0);
        for at in 0..BUSY_TRIES as u64 {
            assert!(matches!(
                after_pull(&mut t, Pull::Busy, key, at),
                Next::AskAgain
            ));
        }
        // The tries ran out: read here, counted as a busy fallback.
        let next = after_pull(&mut t, Pull::Busy, key, 9);
        assert!(matches!(next, Next::ReadHere(Some(true))), "{next:?}");
        // Other noes: counted apart when a poller was asked, not otherwise.
        let asked = after_pull(&mut t, Pull::ReadHere { asked: true }, key, 9);
        assert!(matches!(asked, Next::ReadHere(Some(false))), "{asked:?}");
        let none = after_pull(&mut t, Pull::ReadHere { asked: false }, key, 9);
        assert!(matches!(none, Next::ReadHere(None)), "{none:?}");
        // An answer steps, whatever came before.
        let answer = LeaderPollResponse::Changed {
            generation: 3,
            members: Vec::new(),
        };
        let pulled = Pulled::of_answer(answer, 0).expect("an answer");
        assert!(matches!(
            after_pull(&mut t, Pull::Answered(pulled), key, 9),
            Next::Step(_)
        ));
    }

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
