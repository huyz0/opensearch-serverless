//! Every counted list of the shard lifecycle messages reserves memory in
//! proportion to what it decodes, not to the count it declares: a count
//! past the bytes left is refused before anything is allocated, and a count
//! the bytes allow, over bytes that do not decode, reserves at most a few
//! items before the refusal. Its own binary, because the counting allocator
//! is process-wide.

use std::net::{IpAddr, Ipv4Addr};

use oss_stock_wire::Error;
use oss_stock_wire::gateway::{
    BatchRequest, NodeGatewayStartedShards, NodeGatewayStartedShardsBatch, NodeStoreFilesMetadata,
    NodeStoreFilesMetadataBatch,
};
use oss_stock_wire::shard::{Index, ShardId};
use oss_testkit::{CountingAllocator, PeakWindow, counting_allocator};
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::stream::{Input, Output, TaskId};
use oss_transport::version::WireVersion;

#[global_allocator]
static ALLOC: CountingAllocator = counting_allocator();

const SIZE: usize = 1 << 20;
/// What a refusal may hold: the reader's own small values and at most a
/// few items reserved ahead, far below one item a declared count.
const HELD: usize = 64 << 10;

type Read = fn(&mut Input<'_>) -> Result<(), Error>;

fn written(write: impl FnOnce(&mut Output<'_>)) -> Vec<u8> {
    let mut buf = Vec::new();
    write(&mut Output::new(&mut buf, SIZE));
    buf
}

fn node() -> Vec<u8> {
    let node = DiscoveryNode {
        name: "rust-1".into(),
        id: "n".into(),
        ephemeral_id: "e".into(),
        host_name: "h".into(),
        host_address: "127.0.0.1".into(),
        address: TransportAddress {
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            host: "127.0.0.1".into(),
            port: 9300,
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: Vec::new(),
        version: WireVersion::SHELL,
    };
    written(|out| node.write(out, true).unwrap())
}

fn shard() -> Vec<u8> {
    let shard = ShardId {
        index: Index {
            name: "logs".into(),
            uuid: "u".into(),
        },
        id: 0,
    };
    written(|out| shard.write(out).unwrap())
}

fn vint(out: &mut Vec<u8>, mut value: u32) {
    while value >= 0x80 {
        out.push(u8::try_from(value & 0x7f).unwrap() | 0x80);
        value >>= 7;
    }
    out.push(u8::try_from(value).unwrap());
}

/// Each counted list, as the bytes before its count and the reader that
/// meets it.
fn lists() -> Vec<(&'static str, Vec<u8>, Read)> {
    let task = written(|out| TaskId::EMPTY.write(out).unwrap());
    let mut store = node();
    store.extend(shard());
    let mut user_data = store.clone();
    user_data.push(0);
    let mut leases = user_data.clone();
    leases.push(0);
    leases.extend([0; 8]);
    let mut hash = store.clone();
    // One file: a name, a length, a checksum and a version, then its hash.
    hash.extend([1, 1, b'f', 1, 0, 0]);
    let mut checkpoint = node();
    // An allocation id, not primary, no exception, then a checkpoint.
    checkpoint.extend([0, 0, 0, 1]);
    checkpoint.extend(shard());
    checkpoint.extend([0; 32]);
    checkpoint.push(0);
    vec![
        ("batch request shards", task, |i| {
            BatchRequest::read(i).map(drop)
        }),
        ("started batch shards", node(), |i| {
            NodeGatewayStartedShardsBatch::read(i).map(drop)
        }),
        ("store batch shards", node(), |i| {
            NodeStoreFilesMetadataBatch::read(i).map(drop)
        }),
        ("snapshot files", store, |i| {
            NodeStoreFilesMetadata::read(i).map(drop)
        }),
        ("commit user data", user_data, |i| {
            NodeStoreFilesMetadata::read(i).map(drop)
        }),
        ("retention leases", leases, |i| {
            NodeStoreFilesMetadata::read(i).map(drop)
        }),
        ("file hash", hash, |i| {
            NodeStoreFilesMetadata::read(i).map(drop)
        }),
        ("checkpoint files", checkpoint, |i| {
            NodeGatewayStartedShards::read(i).map(drop)
        }),
    ]
}

fn allocated(input: &[u8], read: Read) -> (bool, usize) {
    let window = PeakWindow::start(&ALLOC);
    let failed = read(&mut Input::new(input)).is_err();
    // Every byte allocated while reading, freed or not: the process peak
    // cannot be reset, and an earlier case's buffers would cloud it.
    (failed, window.allocated_bytes())
}

#[test]
fn a_declared_count_never_reserves_past_what_decodes() {
    for (what, before, read) in lists() {
        // A count past the bytes left.
        let mut message = before.clone();
        vint(&mut message, u32::try_from(i32::MAX).unwrap());
        message.resize(SIZE, 0xff);
        let (failed, held) = allocated(&message, read);
        assert!(failed, "{what}: a count of i32::MAX was read");
        assert!(held < HELD, "{what}: held {held} bytes for a refused count");

        // As many items as the bytes allow, none of which decodes. A hash's
        // items are bytes, which any bytes decode to, so it has only the
        // first case.
        if what == "file hash" {
            continue;
        }
        let mut message = before;
        vint(&mut message, u32::try_from(SIZE / 8).unwrap());
        message.resize(SIZE, 0xff);
        let (failed, held) = allocated(&message, read);
        assert!(failed, "{what}: undecodable items were read");
        assert!(held < HELD, "{what}: held {held} bytes reserving ahead");
    }
}
