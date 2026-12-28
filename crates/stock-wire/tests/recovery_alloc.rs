//! Every counted list of the recovery and replicated sync messages reserves
//! memory in proportion to what it decodes, not to the count it declares: a
//! count past the bytes left is refused before anything is allocated, and a
//! count the bytes allow, over bytes that do not decode, reserves at most a
//! few items before the refusal. Its own binary, because the counting
//! allocator is process-wide.

use oss_stock_wire::Error;
use oss_stock_wire::recovery::{
    FilesInfoRequest, HandoffPrimaryContextRequest, RawRouting, RecoveryResponse,
    TranslogOperationsRequest,
};
use oss_stock_wire::replication::{ResyncReplicationRequest, RetentionLeases};
use oss_stock_wire::shard::{Index, ShardId};
use oss_testkit::{CountingAllocator, PeakWindow, counting_allocator};
use oss_transport::stream::{Input, Output, TaskId};

#[global_allocator]
static ALLOC: CountingAllocator = counting_allocator();

const SIZE: usize = 1 << 20;
/// What a refusal may hold: the reader's own small values and at most a
/// few items reserved ahead, far below one item a declared count.
const HELD: usize = 64 << 10;

type Read = fn(&mut Input<'_>) -> Result<(), Error>;

/// How a list's count is written.
#[derive(Clone, Copy)]
enum Count {
    VInt,
    Int,
}

fn written(write: impl FnOnce(&mut Output<'_>)) -> Vec<u8> {
    let mut buf = Vec::new();
    write(&mut Output::new(&mut buf, SIZE));
    buf
}

/// A recovery request's parent, request number, recovery id and shard.
fn recovery_prefix() -> Vec<u8> {
    let shard = ShardId {
        index: Index {
            name: "logs".into(),
            uuid: "u".into(),
        },
        id: 0,
    };
    written(|out| {
        TaskId::EMPTY.write(out).unwrap();
        out.long(1).unwrap();
        out.long(1).unwrap();
        shard.write(out).unwrap();
    })
}

/// The recorded resync with no operations, less its count of them.
fn resync_prefix() -> Vec<u8> {
    let line = include_str!("fixtures/recovery.txt")
        .lines()
        .find(|l| l.starts_with("resync\tnone\t"))
        .unwrap();
    let hex = line.rsplit('\t').next().unwrap();
    let mut bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i.saturating_add(2)).unwrap(), 16).unwrap())
        .collect();
    assert_eq!(bytes.pop(), Some(0), "the row ends with its empty count");
    bytes
}

/// Each counted list, as the bytes before its count, how the count is
/// written and the reader that meets it.
fn lists() -> Vec<(&'static str, Vec<u8>, Count, Read)> {
    let mut handoff = written(|out| {
        TaskId::EMPTY.write(out).unwrap();
        out.long(1).unwrap();
    });
    // The shard, then the cluster state version.
    handoff.extend_from_slice(&recovery_prefix()[17..]);
    handoff.push(1);
    vec![
        ("files info names", recovery_prefix(), Count::VInt, |i| {
            FilesInfoRequest::read(i).map(drop)
        }),
        ("recovery operations", recovery_prefix(), Count::Int, |i| {
            TranslogOperationsRequest::read(i).map(drop)
        }),
        ("resync operations", resync_prefix(), Count::VInt, |i| {
            ResyncReplicationRequest::read(i).map(drop)
        }),
        ("retention leases", vec![1, 1], Count::VInt, |i| {
            RetentionLeases::read(i).map(drop)
        }),
        ("recovered file names", Vec::new(), Count::VInt, |i| {
            RecoveryResponse::read(i).map(drop)
        }),
        ("primary context checkpoints", handoff, Count::VInt, |i| {
            HandoffPrimaryContextRequest::read(i, RawRouting::read).map(drop)
        }),
    ]
}

fn count(out: &mut Vec<u8>, how: Count, value: u32) {
    match how {
        Count::Int => out.extend_from_slice(&value.to_be_bytes()),
        Count::VInt => {
            let mut value = value;
            while value >= 0x80 {
                out.push(u8::try_from(value & 0x7f).unwrap() | 0x80);
                value >>= 7;
            }
            out.push(u8::try_from(value).unwrap());
        }
    }
}

fn allocated(input: &[u8], read: Read) -> (bool, usize) {
    let window = PeakWindow::start(&ALLOC);
    let failed = read(&mut Input::new(input)).is_err();
    (failed, window.allocated_bytes())
}

#[test]
fn a_declared_count_never_reserves_past_what_decodes() {
    for (what, before, how, read) in lists() {
        // A count past the bytes left.
        let mut message = before.clone();
        count(&mut message, how, u32::try_from(i32::MAX).unwrap());
        message.resize(SIZE, 0xff);
        let (failed, held) = allocated(&message, read);
        assert!(failed, "{what}: a count of i32::MAX was read");
        assert!(held < HELD, "{what}: held {held} bytes for a refused count");

        // As many items as the bytes allow, none of which decodes.
        let mut message = before;
        count(&mut message, how, u32::try_from(SIZE / 32).unwrap());
        message.resize(SIZE, 0xff);
        let (failed, held) = allocated(&message, read);
        assert!(failed, "{what}: undecodable items were read");
        assert!(held < HELD, "{what}: held {held} bytes reserving ahead");
    }
}
