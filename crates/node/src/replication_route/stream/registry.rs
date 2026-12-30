//! How a server learns of the follows it serves (docs/specs/replication
//! AC-17, AC-19).
//!
//! A node serves the registry buckets it ranks first for among the live
//! members. It reads every page of a bucket it gains (no LIST), when it
//! first learns the members and at each change, and forgets a bucket it
//! loses. `_start`, `_stop` and the end of a first copy nudge the bucket's
//! server, which then reads that follow's record; while it serves a bucket
//! with follows it reads the bucket again every `registry_read_millis`, the
//! backstop for a lost nudge. A bucket with none is read only when the
//! members change.

use std::collections::BTreeSet;
use std::sync::Arc;

use super::super::ReplicationService;
use super::held::Table;
use super::settle::{drop_same, same_follow};
use super::{BUCKET_RETRY_MILLIS, Tuning};
use crate::writer::migrate::bucket::{self, Kind};
use crate::writer::migrate::follow::{self, Follow, State};

/// Why a follow past a node's cap is not served, as its record says.
const PAST_CAP: &str = "not served: its bucket's node serves serverless.replication.max_followed_shards shards, or has no memory for more";

/// The name a registry bucket's server is ranked for.
fn role_of(b: u32) -> String {
    // ALLOC: one name a bucket a pass, bounded by the bucket count.
    format!("replication-bucket-{b}")
}

impl ReplicationService {
    /// The node serving follow `follower`'s registry bucket now, and its
    /// bucket; `None` with no registry or no live members.
    fn server_of(&self, follower: &str) -> Option<(String, u32)> {
        let fleet = self.fleet.as_ref()?;
        let count = self.bucket_count().ok()?;
        let b = bucket::bucket_of(follower, count);
        let live = fleet.get();
        let first = oss_cluster::placement::reapers_for(&role_of(b), live.iter(), 1)
            .first()
            .map(|n| (*n).to_owned());
        first.map(|n| (n, b))
    }

    /// Tells the server of `follower`'s bucket that its follow started,
    /// stopped or moved on: best effort, a lost word is caught by the
    /// server's next read of the bucket.
    pub(in super::super) fn nudge_server(&self, follower: &str) {
        let Some((node, _)) = self.server_of(follower) else {
            return;
        };
        if node == self.node {
            self.stream.nudged(follower);
            return;
        }
        if let Err(e) = self.role.follow_nudge_remote(&node, follower) {
            oss_obs::warn!(
                "replication nudge not delivered",
                index = follower,
                node = node.as_str(),
                reason = e.as_str()
            );
        }
    }

    /// Serves the buckets this node ranks first for: forgets those it
    /// lost, and reads each it gained.
    pub(super) fn own(&self, tuning: &Tuning) {
        let Some(fleet) = &self.fleet else {
            return;
        };
        let live = fleet.get();
        if live.is_empty() {
            return;
        }
        let count = match self.registry_count() {
            Ok(Some(count)) => count,
            // No follow was ever registered: nothing to serve.
            Ok(None) => return,
            Err(e) => {
                oss_obs::warn!("replication buckets not read", reason = e.as_str());
                self.stream.lock().members = true;
                return;
            }
        };
        // ALLOC: one number a bucket served, at most the bucket count.
        let owned: BTreeSet<u32> = (0..count)
            .filter(|b| {
                oss_cluster::placement::reapers_for(&role_of(*b), live.iter(), 1)
                    .contains(&self.node.as_str())
            })
            .collect();
        let (lost, gained) = {
            let inner = self.stream.lock();
            // ALLOC: as above.
            let lost: Vec<u32> = inner
                .served
                .keys()
                .filter(|b| !owned.contains(b))
                .copied()
                .collect();
            // ALLOC: as above.
            let gained: Vec<u32> = owned
                .iter()
                .filter(|b| !inner.served.contains_key(b))
                .copied()
                .collect();
            (lost, gained)
        };
        for b in lost {
            self.forget(b);
        }
        for b in gained {
            self.read_bucket(b, tuning);
        }
    }

    /// The registry's bucket count, `None` before any follow registered it.
    fn registry_count(&self) -> Result<Option<u32>, String> {
        if let Some(count) = self.stream.lock().count {
            return Ok(Some(count));
        }
        let count = bucket::count_if_set(&*self.store, &bucket::replications(&self.base))?;
        if let Some(count) = count {
            self.stream.lock().count = Some(count);
        }
        Ok(count)
    }

    /// Forgets bucket `b`: its follows are dropped and their janitor told.
    fn forget(&self, b: u32) {
        let mut inner = self.stream.lock();
        inner.served.remove(&b);
        let mut ended = Vec::new();
        for name in inner.table.of_bucket(b) {
            let Some(held) = inner.table.get_mut(&name) else {
                continue;
            };
            let follow = Arc::clone(&held.follow);
            if drop_same(&mut inner, &follow) {
                // ALLOC: one uuid a follow dropped, bounded by those held.
                ended.push(follow.follower_uuid.clone());
            }
        }
        drop(inner);
        for uuid in ended {
            self.role.follow_ended(&uuid);
        }
    }

    /// Reads every page of bucket `b` and holds its `syncing` follows,
    /// dropping those held that it no longer names as active.
    pub(super) fn read_bucket(&self, b: u32, tuning: &Tuning) {
        let entries = match bucket::scan(&*self.store, &bucket::replications(&self.base), b) {
            Ok(entries) => entries,
            Err(e) => {
                oss_obs::warn!(
                    "replication bucket not read",
                    bucket = b,
                    reason = e.as_str()
                );
                let mut inner = self.stream.lock();
                inner.retry.insert(b);
                inner.retry_at = crate::clock::now_millis().saturating_add(BUCKET_RETRY_MILLIS);
                return;
            }
        };
        // ALLOC: one name a follow of the bucket, bounded by its pages.
        let named: BTreeSet<&str> = entries
            .iter()
            .filter(|e| e.kind == Kind::Replication)
            .map(|e| e.id.as_str())
            .collect();
        let gone: Vec<String> = {
            let mut inner = self.stream.lock();
            inner.served.insert(b, !named.is_empty());
            inner
                .table
                .of_bucket(b)
                .into_iter()
                .filter(|n| !named.contains(n.as_str()))
                .collect()
        };
        for name in gone {
            self.drop_named(&name);
        }
        for name in named {
            self.consider(name, b, tuning);
        }
    }

    /// Reads again each served bucket with follows, and schedules the next.
    pub(super) fn reread(&self, tuning: &Tuning, now: u64) {
        let buckets: Vec<u32> = {
            let mut inner = self.stream.lock();
            inner.registry_due = now.saturating_add(tuning.registry);
            inner
                .served
                .iter()
                .filter(|(_, held)| **held)
                .map(|(b, _)| *b)
                .collect()
        };
        for b in buckets {
            self.read_bucket(b, tuning);
        }
    }

    /// Reads the record of the follow a nudge named, when this node serves
    /// its bucket.
    pub(super) fn consider_nudged(&self, follower: &str, tuning: &Tuning) {
        let Ok(Some(count)) = self.registry_count() else {
            return;
        };
        let b = bucket::bucket_of(follower, count);
        let served = self.stream.lock().served.contains_key(&b);
        if !served {
            // A nudge can come before this node read the members: the
            // bucket it gains then is read whole.
            return;
        }
        self.stream.lock().served.insert(b, true);
        self.consider(follower, b, tuning);
    }

    /// Drops the follow held into `name`, telling its janitor.
    fn drop_named(&self, name: &str) {
        let mut inner = self.stream.lock();
        let Some(held) = inner.table.get_mut(name) else {
            return;
        };
        let follow = Arc::clone(&held.follow);
        let dropped = drop_same(&mut inner, &follow);
        drop(inner);
        if dropped {
            self.role.follow_ended(&follow.follower_uuid);
        }
    }

    /// Reads follow `follower`'s record, one GET, and holds it while it is
    /// `syncing`, or drops it.
    fn consider(&self, follower: &str, b: u32, tuning: &Tuning) {
        match follow::read(&*self.store, &self.base, follower) {
            Ok(Some((record, generation))) if record.state == State::Syncing => {
                self.hold(record, generation, b, tuning);
            }
            // Still in its first copy: the node copying it nudges when done.
            Ok(Some((record, _))) if record.state == State::Bootstrapping => {}
            Ok(_) => self.drop_named(follower),
            Err(e) => {
                oss_obs::warn!(
                    "replication record not read",
                    index = follower,
                    reason = e.as_str()
                );
                let mut inner = self.stream.lock();
                inner.retry.insert(b);
                inner.retry_at = crate::clock::now_millis().saturating_add(BUCKET_RETRY_MILLIS);
            }
        }
    }

    /// Holds `record`, read at `generation`, under the cap and its memory;
    /// a follow past either is left unserved, its record saying why.
    fn hold(&self, record: Follow, generation: u64, b: u32, tuning: &Tuning) {
        let now = crate::clock::now_millis();
        let mut inner = self.stream.lock();
        let held_same = inner
            .table
            .get_mut(&record.follower)
            .is_some_and(|h| same_follow(&h.follow, &record));
        if held_same {
            inner.table.hold(Arc::new(record), generation, b, now);
            return;
        }
        let replaced = inner
            .table
            .get_mut(&record.follower)
            .map(|h| Arc::clone(&h.follow));
        if let Some(old) = &replaced {
            drop_same(&mut inner, old);
        }
        let shards = usize::try_from(record.shards).unwrap_or(usize::MAX);
        let bytes = Table::bytes_of(&record);
        let room = inner.table.shards().saturating_add(shards) <= tuning.max_shards
            && match &mut inner.reserved {
                Some(r) => r.try_grow(bytes).is_ok(),
                None => match self.budget.try_reserve(oss_mem::Pool::OpenIndexes, bytes) {
                    Ok(r) => {
                        inner.reserved = Some(r);
                        true
                    }
                    Err(_) => false,
                },
            };
        if room {
            inner.table.hold(Arc::new(record), generation, b, now);
            drop(inner);
            self.stream.poke();
        } else {
            drop(inner);
            oss_obs::warn!(
                "replication follow not served: past this node's cap",
                index = record.follower.as_str(),
                shards = record.shards
            );
            if record.reason.as_deref() != Some(PAST_CAP) {
                // ALLOC: one reason a follow refused.
                let reason = Some(PAST_CAP.to_owned());
                let _ = self.rewrite(&record, generation, State::Syncing, reason);
            }
        }
        if let Some(old) = replaced {
            self.role.follow_ended(&old.follower_uuid);
        }
    }
}
