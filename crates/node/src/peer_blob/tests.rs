//! docs/specs/peer-blob-copy AC-2 to AC-7.

use std::sync::{Arc, Mutex};

use oss_blob::copy::{Blob, NoPace};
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
    for (key, bytes) in blobs {
        local
            .put(key, &mut SliceSource::new(bytes), &mut [0u8; BUF])
            .unwrap();
    }
    let budget = budget(transport);
    let handler = BlobReadHandler::new(local.clone(), vec!["segments/".to_owned()], budget.clone());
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
        read_all(&into, "segments/s/t=1/a", ByteRange::Full, BUF).unwrap(),
        a
    );
    assert_eq!(
        read_all(&into, "segments/s/t=1/b", ByteRange::Full, BUF).unwrap(),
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
fn ac3_ranged_reads_missing_keys_ranges_past_the_end_and_head() {
    let a = body(10_000, 3);
    let peer = peer_holding(
        &[
            ("segments/s/t=1/a", a.clone()),
            ("segments/s/t=1/e", Vec::new()),
        ],
        8 << 20,
    );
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
            len: 100,
        },
        1_000,
    )
    .unwrap();
    assert_eq!(tail, a[9_990..]);
    assert!(
        read_all(&store, "segments/s/t=1/e", ByteRange::Full, 64)
            .unwrap()
            .is_empty()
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
        BlobError::InvalidRange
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
        2,
        "the two failed reads are counted"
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
fn ac4_a_key_outside_the_copied_prefixes_is_not_found_and_never_read() {
    let peer = peer_holding(&[("indices/i", b"descriptor".to_vec())], 8 << 20);
    let before = peer.local.meter().total();
    let store = PeerBlobStore::new(peer.peer.clone());
    assert_eq!(
        read_all(&store, "indices/i", ByteRange::Full, 64).unwrap_err(),
        BlobError::NotFound
    );
    assert!(store.head("indices/i").unwrap().is_none());
    assert_eq!(
        peer.local.meter().total(),
        before,
        "the local store is never asked"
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

/// A peer whose answers break the protocol in a chosen way.
#[derive(Default)]
struct Faulty {
    object_len: Mutex<u64>,
    shrink: bool,
    short: bool,
    long: bool,
    // After the first answer, the blob is this long.
    then: Option<u64>,
    answered: Mutex<bool>,
}

impl BlobPeer for Faulty {
    fn read(
        &self,
        ask: &BlobReadRequest,
        answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
    ) -> BlobResult<()> {
        let mut len = self.object_len.lock().unwrap();
        let object_len = *len;
        if self.shrink {
            *len = len.saturating_sub(1);
        }
        drop(len);
        let mut answered = self.answered.lock().unwrap();
        if let Some(then) = self.then.filter(|_| *answered)
            && ask.start >= then
        {
            return answer(BlobReadResponse::PastEnd { object_len: then });
        }
        *answered = true;
        drop(answered);
        let want = u64::from(ask.len).min(object_len.saturating_sub(ask.start));
        let n = if self.short {
            want.saturating_sub(1)
        } else if self.long {
            want.saturating_add(1)
        } else {
            want
        };
        let bytes = vec![1u8; usize::try_from(n).unwrap()];
        answer(BlobReadResponse::Found {
            object_len,
            bytes: &bytes,
        })
    }
}

#[test]
fn ac6_an_inconsistent_peer_fails_the_get_and_the_copy_leaves_nothing() {
    let cases = [
        Faulty {
            shrink: true,
            ..Faulty::default()
        },
        Faulty {
            short: true,
            ..Faulty::default()
        },
        Faulty {
            long: true,
            ..Faulty::default()
        },
        Faulty {
            then: Some(100),
            ..Faulty::default()
        },
    ];
    for faulty in cases {
        *faulty.object_len.lock().unwrap() = 10_000;
        let source = Arc::new(PeerBlobStore::new(Arc::new(faulty)));
        let dir = TempDir::new("peer-blob-faulty");
        let into = FsStore::new(dir.path()).unwrap();
        let err = RelayCopier::new(source, Arc::new(NoPace))
            .copy(
                &[Blob::new("segments/s/t=1/a", 10_000)],
                &into,
                &mut [0u8; BUF],
            )
            .unwrap_err();
        assert!(matches!(err, BlobError::Protocol(_)), "{err:?}");
        assert!(into.head("segments/s/t=1/a").unwrap().is_none());
    }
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
fn ac6_a_peer_that_finds_bytes_past_the_end_is_a_protocol_error() {
    struct PastEndFound;
    impl BlobPeer for PastEndFound {
        fn read(
            &self,
            _ask: &BlobReadRequest,
            answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
        ) -> BlobResult<()> {
            answer(BlobReadResponse::Found {
                object_len: 5,
                bytes: &[],
            })
        }
    }
    let store = PeerBlobStore::new(Arc::new(PastEndFound));
    let err = read_all(
        &store,
        "segments/k",
        ByteRange::From { start: 9, len: 1 },
        64,
    )
    .unwrap_err();
    assert!(matches!(err, BlobError::Protocol(_)), "{err:?}");
}

#[test]
fn a_missing_reply_is_unavailable_and_a_garbled_one_a_protocol_error() {
    let mut seen = 0u32;
    let mut count = |_: BlobReadResponse<'_>| {
        seen = seen.saturating_add(1);
        Ok(())
    };
    assert_eq!(
        super::deliver(None, 8, &mut count).unwrap_err(),
        BlobError::Unavailable
    );
    assert!(matches!(
        super::deliver(Some(&[9]), 8, &mut count).unwrap_err(),
        BlobError::Protocol(_)
    ));
    let mut reply = Vec::new();
    BlobReadResponse::NotFound
        .write(&mut Output::new(&mut reply, 64))
        .unwrap();
    super::deliver(Some(&reply), 8, &mut count).unwrap();
    assert_eq!(seen, 1);
}
