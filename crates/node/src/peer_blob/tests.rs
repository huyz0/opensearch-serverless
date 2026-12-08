//! docs/specs/peer-blob-copy AC-2 to AC-7.

use std::sync::{Arc, Mutex};

use oss_blob::copy::{Blob, Extents, NoPace, local_key};
use oss_blob::{
    BlobError, BlobResult, BlobStore, ByteRange, FsStore, RelayCopier, S3Op, ShardCopier,
    SliceSource,
};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_testkit::TempDir;
use oss_transport::actions::blob::{
    BLOB_READ_ACTION, BlobReadRequest, BlobReadResponse, MAX_BLOB_READ_BYTES,
};
use oss_transport::exception::RemoteException;
use oss_transport::frame::VariableHeader;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use super::{BlobPeer, BlobReadHandler, PeerBlobStore};

const BUF: usize = 4096;

fn body(n: usize, seed: u8) -> Vec<u8> {
    (0..n)
        .map(|i| (i as u8).wrapping_mul(13).wrapping_add(seed))
        .collect()
}

fn budget(transport: usize) -> MemoryBudget {
    let config = BudgetConfig::new(64 << 20)
        .with_pool(Pool::Transport, transport)
        .expect("fits");
    MemoryBudget::new(&config)
}

/// Calls the handler in process, as the transport server would.
struct InProcess {
    handler: BlobReadHandler,
    calls: Mutex<u32>,
}

impl InProcess {
    fn answer(&self, ask: &BlobReadRequest) -> Result<Vec<u8>, RemoteException> {
        let mut message = Vec::new();
        ask.write(&mut Output::new(&mut message, 1 << 16)).unwrap();
        let variable = VariableHeader::default();
        let request = Request {
            action: BLOB_READ_ACTION,
            variable: &variable,
            message: &message,
            version: WireVersion::SHELL,
        };
        let mut reply = Vec::new();
        self.handler
            .handle(&request, &mut Output::new(&mut reply, 4 << 20))?;
        Ok(reply)
    }
}

impl BlobPeer for InProcess {
    fn read(
        &self,
        ask: &BlobReadRequest,
        answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
    ) -> BlobResult<()> {
        let mut calls = self.calls.lock().unwrap();
        *calls = calls.saturating_add(1);
        drop(calls);
        let reply = self.answer(ask).map_err(|_| BlobError::Unavailable)?;
        answer(BlobReadResponse::read(&mut Input::new(&reply), ask.len).unwrap())
    }
}

struct Peer {
    _dir: TempDir,
    local: Arc<FsStore>,
    budget: MemoryBudget,
    peer: Arc<InProcess>,
}

fn peer_holding(blobs: &[(&str, Vec<u8>)], transport: usize) -> Peer {
    let dir = TempDir::new("peer-blob");
    let local = Arc::new(FsStore::new(dir.path()).unwrap());
    let extents = Arc::new(Extents::new(64));
    for (key, bytes) in blobs {
        let len = bytes.len() as u64;
        local
            .put(
                &local_key(key, 0, len),
                &mut SliceSource::new(bytes),
                &mut [0u8; BUF],
            )
            .unwrap();
        if len > 0 {
            extents.hold(key, 0, len).unwrap();
        }
    }
    let budget = budget(transport);
    let handler = BlobReadHandler::new(local.clone(), extents, budget.clone());
    Peer {
        _dir: dir,
        local,
        budget,
        peer: Arc::new(InProcess {
            handler,
            calls: Mutex::new(0),
        }),
    }
}

fn read_all(store: &dyn BlobStore, key: &str, range: ByteRange, buf: usize) -> BlobResult<Vec<u8>> {
    let mut out = Vec::new();
    store.get(key, range, &mut vec![0u8; buf], &mut |c: &[u8]| {
        assert!(c.len() <= buf, "a chunk never exceeds the buffer");
        out.extend_from_slice(c);
        Ok(())
    })?;
    Ok(out)
}

#[test]
fn ac2_a_relay_copy_from_a_peer_is_byte_for_byte_with_one_call_per_chunk() {
    let a = body(10_000, 1);
    let b = body(BUF, 2);
    let peer = peer_holding(
        &[
            ("segments/s/t=1/a", a.clone()),
            ("segments/s/t=1/b", b.clone()),
        ],
        8 << 20,
    );
    let source = Arc::new(PeerBlobStore::new(peer.peer.clone()));
    let dir = TempDir::new("peer-blob-into");
    let into = FsStore::new(dir.path()).unwrap();
    let wanted = [
        Blob::new("segments/s/t=1/a", a.len() as u64),
        Blob::new("segments/s/t=1/b", b.len() as u64),
    ];
    let copier = RelayCopier::new(source.clone(), Arc::new(NoPace));
    let report = copier.copy(&wanted, &into, &mut [0u8; BUF]).unwrap();
    assert_eq!((report.copied, report.present), (2, 0));
    assert_eq!(
        read_all(
            &into,
            &local_key("segments/s/t=1/a", 0, 10_000),
            ByteRange::Full,
            BUF
        )
        .unwrap(),
        a
    );
    assert_eq!(
        read_all(
            &into,
            &local_key("segments/s/t=1/b", 0, BUF as u64),
            ByteRange::Full,
            BUF
        )
        .unwrap(),
        b
    );
    // ceil(10,000 / 4,096) = 3 chunks, then 1 for the 4,096-byte blob.
    assert_eq!(*peer.peer.calls.lock().unwrap(), 4);
    assert_eq!(source.meter().count(S3Op::GetRange), 4);

    let again = copier.copy(&wanted, &into, &mut [0u8; BUF]).unwrap();
    assert_eq!((again.copied, again.present), (0, 2));
    assert_eq!(
        *peer.peer.calls.lock().unwrap(),
        4,
        "no call on a second run"
    );
}

#[test]
fn ac3_ranged_reads_missing_keys_ranges_past_the_held_end_and_head() {
    let a = body(10_000, 3);
    let peer = peer_holding(&[("segments/s/t=1/a", a.clone())], 8 << 20);
    let store = PeerBlobStore::new(peer.peer.clone());

    let got = read_all(
        &store,
        "segments/s/t=1/a",
        ByteRange::From {
            start: 4_000,
            len: 5_000,
        },
        1_000,
    )
    .unwrap();
    assert_eq!(got, a[4_000..9_000]);
    let tail = read_all(
        &store,
        "segments/s/t=1/a",
        ByteRange::From {
            start: 9_990,
            len: 10,
        },
        1_000,
    )
    .unwrap();
    assert_eq!(tail, a[9_990..]);
    // A range the peer holds only part of is one it does not hold: its
    // length is its extent's end, not the blob's.
    assert_eq!(
        read_all(
            &store,
            "segments/s/t=1/a",
            ByteRange::From {
                start: 9_990,
                len: 100,
            },
            1_000,
        )
        .unwrap_err(),
        BlobError::NotFound
    );
    assert_eq!(
        read_all(
            &store,
            "segments/s/t=1/a",
            ByteRange::From {
                start: 10_000,
                len: 1
            },
            64
        )
        .unwrap_err(),
        BlobError::NotFound,
        "past the held extent, the peer holds nothing"
    );
    assert_eq!(
        read_all(&store, "segments/s/t=1/none", ByteRange::Full, 64).unwrap_err(),
        BlobError::NotFound
    );
    assert_eq!(
        store.head("segments/s/t=1/a").unwrap().map(|m| m.len),
        Some(10_000)
    );
    assert!(store.head("segments/s/t=1/none").unwrap().is_none());
    assert_eq!(store.meter().count(S3Op::Head), 2);
    assert_eq!(
        store.meter().errors(),
        3,
        "the three failed reads are counted"
    );
    assert_eq!(
        store
            .get(
                "segments/s/t=1/a",
                ByteRange::From { start: 0, len: 0 },
                &mut [0u8; 8],
                &mut |_: &[u8]| Ok(())
            )
            .unwrap_err(),
        BlobError::InvalidArgument("a range of no bytes")
    );
    assert!(
        store
            .get("", ByteRange::Full, &mut [0u8; 8], &mut |_: &[u8]| Ok(()))
            .is_err()
    );
    assert!(store.head("").is_err());
}

#[test]
fn ac3_a_chunk_is_never_larger_than_one_mebibyte() {
    let big = body((MAX_BLOB_READ_BYTES as usize) + 10, 4);
    let peer = peer_holding(&[("segments/s/t=1/big", big.clone())], 8 << 20);
    let store = PeerBlobStore::new(peer.peer.clone());
    let got = read_all(&store, "segments/s/t=1/big", ByteRange::Full, 4 << 20).unwrap();
    assert_eq!(got, big);
    assert_eq!(*peer.peer.calls.lock().unwrap(), 2);
}

#[test]
fn ac4_bytes_no_held_extent_covers_are_not_found_and_never_read() {
    let peer = peer_holding(&[("segments/s/t=1/a", body(10_000, 6))], 8 << 20);
    // The descriptor is on the peer's disk, under its own key and as if
    // copied, but no extent of it is held.
    for key in ["indices/i", &local_key("indices/i", 0, 10)] {
        peer.local
            .put(key, &mut SliceSource::new(b"descriptor"), &mut [0u8; 16])
            .unwrap();
    }
    let before = peer.local.meter().total();
    let store = PeerBlobStore::new(peer.peer.clone());
    for key in [
        "indices/i",
        "segments/../indices/i",
        "segments/s/t=1/a#0:10000",
    ] {
        assert_eq!(
            read_all(&store, key, ByteRange::Full, 64).unwrap_err(),
            BlobError::NotFound,
            "{key}"
        );
    }
    assert!(store.head("indices/i").unwrap().is_none());
    assert_eq!(
        peer.local.meter().total(),
        before,
        "the local store is never asked"
    );
    // A held key's range past its extent is not found either.
    assert_eq!(
        read_all(
            &store,
            "segments/s/t=1/a",
            ByteRange::From {
                start: 10_000,
                len: 5
            },
            64
        )
        .unwrap_err(),
        BlobError::NotFound
    );
}

#[test]
fn ac5_an_answer_the_pool_cannot_hold_is_refused_and_the_reservation_returns() {
    let a = body(10_000, 5);
    let peer = peer_holding(&[("segments/s/t=1/a", a)], 8 << 10);
    let ask = BlobReadRequest {
        key: "segments/s/t=1/a".to_owned(),
        start: 0,
        len: 8 << 10,
        ..BlobReadRequest::default()
    };
    let refused = peer.peer.answer(&ask).unwrap_err();
    assert!(
        format!("{refused:?}").contains("TOO_MANY_REQUESTS"),
        "{refused:?}"
    );
    let small = BlobReadRequest {
        len: 2 << 10,
        ..ask
    };
    assert!(peer.peer.answer(&small).is_ok());
    assert!(
        peer.peer.answer(&small).is_ok(),
        "the first answer's reservation was released"
    );
    assert_eq!(peer.budget.in_use(Pool::Transport), 0);
}

#[test]
fn ac5_a_malformed_request_is_a_bad_request() {
    let peer = peer_holding(&[], 1 << 20);
    let variable = VariableHeader::default();
    let request = Request {
        action: BLOB_READ_ACTION,
        variable: &variable,
        message: &[0xff],
        version: WireVersion::SHELL,
    };
    let err = peer
        .peer
        .handler
        .handle(&request, &mut Output::new(&mut Vec::new(), 64))
        .unwrap_err();
    assert!(format!("{err:?}").contains("BAD_REQUEST"));
}

#[test]
fn ac7_writes_deletes_listings_and_registers_are_denied_without_a_call() {
    let peer = peer_holding(&[], 1 << 20);
    let store = PeerBlobStore::new(peer.peer.clone());
    let mut buf = [0u8; 8];
    let denied = |r: BlobResult<()>| assert_eq!(r.unwrap_err(), BlobError::Denied);
    denied(store.put("segments/k", &mut SliceSource::new(b"x"), &mut buf));
    denied(
        store
            .create_if_absent("segments/k", &mut SliceSource::new(b"x"), &mut buf)
            .map(|_| ()),
    );
    denied(store.delete("segments/k"));
    denied(store.delete_many(&["segments/k"]));
    // LIST: refused by the peer store, never issued.
    denied(
        store
            .list_prefix("segments/", None, 10, &mut |_, _| {})
            .map(|_| ()),
    );
    // LIST: refused by the peer store, never issued.
    denied(
        store
            .list_children("segments/", None, 10, &mut |_| {})
            .map(|_| ()),
    );
    denied(store.read_register("r", &mut buf).map(|_| ()));
    denied(store.swap_register("r", 1, b"v").map(|_| ()));
    denied(store.create_register("r", b"v").map(|_| ()));
    denied(store.delete_register("r", 1).map(|_| ()));
    assert_eq!(*peer.peer.calls.lock().unwrap(), 0);
    assert_eq!(store.meter().total(), 0);
}

#[test]
fn ac2_a_pack_extent_copies_from_a_peer_holding_only_that_extent() {
    let pack = body(30_000, 9);
    let dir = TempDir::new("peer-blob-pack");
    let local = Arc::new(FsStore::new(dir.path()).unwrap());
    let run = &pack[1_000..3_000];
    local
        .put(
            &local_key("packs/n/e=1/0", 1_000, 2_000),
            &mut SliceSource::new(run),
            &mut [0u8; BUF],
        )
        .unwrap();
    let extents = Arc::new(Extents::new(4));
    extents.hold("packs/n/e=1/0", 1_000, 2_000).unwrap();
    let handler = BlobReadHandler::new(local.clone(), extents, budget(8 << 20));
    let source = Arc::new(PeerBlobStore::new(Arc::new(InProcess {
        handler,
        calls: Mutex::new(0),
    })));
    let into_dir = TempDir::new("peer-blob-pack-into");
    let into = FsStore::new(into_dir.path()).unwrap();
    let held = Arc::new(Extents::new(4));
    let report = RelayCopier::new(source.clone(), Arc::new(NoPace))
        .with_extents(held.clone())
        .copy(
            &[Blob::extent("packs/n/e=1/0", 1_000, 2_000)],
            &into,
            &mut [0u8; BUF],
        )
        .unwrap();
    assert_eq!((report.copied, report.bytes), (1, 2_000));
    // A run wholly before the held extent is not found without a local read.
    let reads = local.meter().total();
    // A run the peer holds only part of: before its start, or spanning
    // past its end, is not found, so a caller falls back to S3.
    for (offset, len) in [(0u64, 500u64), (500, 1_000), (2_500, 1_000)] {
        let err = RelayCopier::new(source.clone(), Arc::new(NoPace))
            .with_extents(held.clone())
            .copy(
                &[Blob::extent("packs/n/e=1/0", offset, len)],
                &into,
                &mut [0u8; BUF],
            )
            .unwrap_err();
        assert_eq!(err, BlobError::NotFound, "{offset}+{len}");
        if offset == 0 {
            assert_eq!(
                local.meter().total(),
                reads,
                "the local store is never asked"
            );
        }
        assert_eq!(
            held.covering("packs/n/e=1/0", offset, len),
            None,
            "the slot is given back"
        );
        assert!(
            into.head(&local_key("packs/n/e=1/0", offset, len))
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(
        held.covering("packs/n/e=1/0", 1_000, 2_000),
        Some((1_000, 2_000))
    );
    assert_eq!(
        read_all(
            &into,
            &local_key("packs/n/e=1/0", 1_000, 2_000),
            ByteRange::Full,
            BUF
        )
        .unwrap(),
        run
    );
}

mod faults;
mod one_call;
