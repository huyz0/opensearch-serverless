//! The transport lanes the shard actions run on, apart from the shared
//! workers that carry the cluster manager's publications.

use oss_stock_wire::bulk::actions::{BULK_SHARD, BULK_SHARD_PRIMARY};
use oss_transport::server::Lane;

use super::{broadcast, close};

/// The write lane's threads waiting, at most: Java's `write` pool queues
/// up to 10,000, but each waiting frame here is held whole in the
/// transport budget, so fewer wait and the rest are rejected sooner.
pub(crate) const WRITE_QUEUE: usize = 1_024;

/// The write lane's threads: as many as the REST server's blocking workers.
/// Java sizes its `write` pool one thread a core because a Java write blocks
/// only for a translog fsync; a write here holds its thread until its log
/// window is written (100 ms by default), so one thread a core let only that
/// many shard bulks of the whole member share a window, and the member sat
/// idle while bulks queued. A waiting write is already bounded by its frame
/// in the transport budget, queued or running, so more threads hold no more
/// memory than the queue already may.
pub(crate) const WRITE_WORKERS: usize = 128;

/// The shard bulks' transport lane: `workers` threads and `queue` waiting,
/// apart from the shared workers. A write may wait on the cluster manager
/// (a dynamic mapping update is acknowledged by the manager, then seen in
/// a newer state, before its writes are logged), and a hop reaching a node
/// that holds no primary yet waits for the state it was routed with; the
/// manager's publications reach the member through the shared workers, so
/// a write waiting there could hold back the state it waits for. A full
/// lane rejects a write (`EsRejectedExecutionException`, 429), as a full
/// Java `write` queue does.
pub(crate) fn write_lane(workers: usize, queue: usize) -> Lane {
    Lane {
        // ALLOC: two action names, once a member.
        actions: vec![BULK_SHARD.to_owned(), BULK_SHARD_PRIMARY.to_owned()],
        workers,
        queue,
        header: None,
    }
}

/// The refresh and flush hops' threads. A hop may wait for the state it was
/// routed with, and a refresh publishes the shard's writes, so they run
/// apart from the shared workers, as the bulks do, and apart from the
/// bulks, so a full write lane never rejects them: Java's `refresh` and
/// `flush` pools queue without rejecting.
pub(crate) const BROADCAST_WORKERS: usize = 8;

/// The lane `refresh[s]` and `flush[s]` run on, `BROADCAST_WORKERS`
/// threads and `queue` waiting.
pub(crate) fn broadcast_lane(queue: usize) -> Lane {
    Lane {
        // ALLOC: two action names, once a member.
        actions: vec![
            broadcast::REFRESH_SHARD.to_owned(),
            broadcast::FLUSH_SHARD.to_owned(),
        ],
        workers: BROADCAST_WORKERS,
        queue,
        header: None,
    }
}

/// The close lane's threads: a close's verify pass may wait for an
/// index's writes in flight, so it runs apart from the shared workers,
/// which carry the publications and follower checks a write in flight may
/// wait on. The first verify of an index waits for its writes; the others
/// then find none.
pub(crate) const CLOSE_WORKERS: usize = 2;

/// The lane `close[s]` and `block/add[s]` run on, `CLOSE_WORKERS` threads
/// and `queue` waiting: both verify passes wait for writes in flight.
pub(crate) fn close_lane(queue: usize) -> Lane {
    Lane {
        // ALLOC: two action names, once a member.
        actions: vec![
            close::CLOSE_SHARD.to_owned(),
            super::block::BLOCK_SHARD.to_owned(),
        ],
        workers: CLOSE_WORKERS,
        queue,
        header: None,
    }
}

/// The lanes the shard actions run on: the write, broadcast and close
/// lanes.
pub(crate) fn lanes() -> Vec<Lane> {
    vec![
        write_lane(WRITE_WORKERS, WRITE_QUEUE),
        broadcast_lane(WRITE_QUEUE),
        close_lane(WRITE_QUEUE),
    ]
}
