//! The fetch a shard's first open asks its writer for: the records past the
//! commit, held for the overlay the worker then builds.

use oss_reader::overlay::local_checkpoint;
use oss_transport::actions::tail::{FetchRequest, NEW, ShardRef};
use oss_transport::stream::TaskId;

use super::{Inner, Job, lock};

impl Inner {
    /// Asks the writer the job's stage names for the records past the
    /// commit, and holds its answer.
    pub(super) fn fetch(&self, job: &Job) {
        let Some(fetching) = &self.fetching else {
            return;
        };
        let Some(writer) = job.stage.writer() else {
            return;
        };
        let (uuid, shard) = (&job.key.0, job.key.1);
        let current = lock(&self.slots)
            .get(&job.key)
            .is_some_and(|slot| slot.stage == job.stage);
        if !current {
            return;
        }
        // ALLOC: one request a shard open, a few short strings.
        let request = FetchRequest {
            parent: TaskId::EMPTY,
            shard: ShardRef {
                index_name: job.commit.index_name().to_owned(),
                index_uuid: uuid.clone(),
                shard: i32::try_from(shard).unwrap_or(i32::MAX),
            },
            after_seq_no: local_checkpoint(job.commit.reader()),
            subscriber: fetching.subscriber.clone(),
            subscription: NEW,
        };
        let sent_at = (fetching.clock)();
        if let Some(answer) = fetching.fetcher.fetch(writer, &request) {
            self.held
                .answered(uuid, shard, writer, NEW, sent_at, &answer);
        }
    }
}
