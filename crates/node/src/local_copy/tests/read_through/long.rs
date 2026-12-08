//! Slice 2 of docs/specs/ebs-holder-routing: a read longer than the
//! caller's buffer, up to 1 MiB, is one peer call; a blob held in part.

use super::*;

// docs/specs/ebs-holder-routing AC-2 (slice 2)
#[test]
fn a_range_longer_than_the_buffer_is_still_asked_of_the_peer() {
    let long = 300_000;
    let peer = store_with(&[SEG], long);
    let dir = TempDir::new("read-through-long");
    let s3 = store_with(&[SEG], long);
    let copies = start(&dir, &s3, 1 << 20, 100);
    assert!(copies.set_peer_source(Arc::new(source(true, Arc::clone(&peer)))));
    let store = copies.reader_store(Arc::clone(&s3) as Arc<dyn BlobStore>);
    assert_eq!(
        read(&*store, SEG, 1_000, 256 << 10),
        body(long, 5)[1_000..263_144]
    );
    assert_eq!((gets(&peer), gets(&s3)), (1, 0));
    let stats = copies.read_through_stats().unwrap();
    assert_eq!((stats.large_asked, stats.large_hits, stats.long), (1, 1, 0));
}

// docs/specs/ebs-holder-routing AC-3 (slice 2)
#[test]
fn a_blob_the_peer_holds_in_part_goes_to_s3_and_cools_that_blob_alone() {
    // The emulator answers a range past its copy's end as invalid, as the
    // read store answers a range its peer holds only in part.
    let peer = store_with(&[SEG], 500);
    let same_shard = "segments/logs#u1#3/t=1/b2";
    peer.put(
        same_shard,
        &mut SliceSource::new(&body(LEN, 5)),
        &mut [0u8; 4096],
    )
    .unwrap();
    let rig = rig(
        "read-through-crossing",
        Some(source(true, Arc::clone(&peer))),
    );
    rig.read_checked(SEG);
    assert_eq!((gets(&peer), gets(&rig.s3)), (1, 1));
    rig.read_checked(SEG);
    assert_eq!((gets(&peer), gets(&rig.s3)), (1, 2), "that blob cools");
    rig.read_checked(same_shard);
    assert_eq!((gets(&peer), gets(&rig.s3)), (2, 2), "the shard does not");
    let stats = rig.stats();
    assert_eq!((stats.crossing, stats.not_found, stats.cooling), (1, 0, 1));
}

// docs/specs/ebs-holder-routing AC-8 (slice 2)
#[test]
fn reads_past_64_kib_are_counted_apart() {
    let long = 300_000;
    let peer = store_with(&[SEG, OTHER], long);
    let dir = TempDir::new("read-through-large");
    let s3 = store_with(&[SEG, OTHER], long);
    let copies = start(&dir, &s3, 1 << 20, 100);
    assert!(copies.set_peer_source(Arc::new(source(true, Arc::clone(&peer)))));
    let store = copies.reader_store(Arc::clone(&s3) as Arc<dyn BlobStore>);
    read(&*store, SEG, 0, 64 << 10);
    let stats = copies.read_through_stats().unwrap();
    assert_eq!(
        (stats.asked, stats.large_asked, stats.large_hits),
        (1, 0, 0)
    );
    // A slow failure of a large read is a large timeout.
    peer.set_latency(
        S3Op::GetRange,
        Latency::fixed(READ_DEADLINE + Duration::from_millis(5)),
    );
    peer.fail_next(S3Op::GetRange, 1);
    read(&*store, OTHER, 0, (64 << 10) + 1);
    let stats = copies.read_through_stats().unwrap();
    assert_eq!(
        (stats.large_asked, stats.timed_out, stats.large_timed_out),
        (1, 1, 1)
    );
}
