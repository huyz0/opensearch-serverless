//! docs/specs/peer-blob-copy AC-6: peers whose answers break the protocol.

use super::*;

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
        assert!(
            into.head(&local_key("segments/s/t=1/a", 0, 10_000))
                .unwrap()
                .is_none()
        );
    }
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
        crate::peer_blob::deliver(None, 8, &mut count).unwrap_err(),
        BlobError::Unavailable
    );
    assert!(matches!(
        crate::peer_blob::deliver(Some(&[9]), 8, &mut count).unwrap_err(),
        BlobError::Protocol(_)
    ));
    let mut reply = Vec::new();
    BlobReadResponse::NotFound
        .write(&mut Output::new(&mut reply, 64))
        .unwrap();
    crate::peer_blob::deliver(Some(&reply), 8, &mut count).unwrap();
    assert_eq!(seen, 1);
}
