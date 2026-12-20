//! The named sources of an ebs holder's copy: order, hand-over, busy
//! sources and the asker's deadline (docs/specs/ebs-accept AC-6).

// ARITH: test offsets are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use super::*;

/// How a source answers besides what it holds.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Serves,
    Down,
    Busy,
    /// Busy for its first calls, then serving.
    BusyFirst(u64),
    /// One byte more than asked.
    OverAnswers,
}

/// A source holding extents of one blob: (start, bytes) each.
struct Source {
    extents: Vec<(u64, Vec<u8>)>,
    mode: Mode,
    calls: AtomicU64,
}

impl Source {
    fn holding(extents: Vec<(u64, Vec<u8>)>) -> Arc<Self> {
        Self::answering(extents, Mode::Serves)
    }

    fn answering(extents: Vec<(u64, Vec<u8>)>, mode: Mode) -> Arc<Self> {
        Arc::new(Self {
            extents,
            mode,
            calls: AtomicU64::new(0),
        })
    }

    fn down() -> Arc<Self> {
        Self::answering(Vec::new(), Mode::Down)
    }
}

impl BlobPeer for Source {
    fn read(
        &self,
        ask: &BlobReadRequest,
        answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
    ) -> BlobResult<()> {
        let before = self.calls.fetch_add(1, Ordering::Relaxed);
        match self.mode {
            Mode::Down => return Err(BlobError::Unavailable),
            Mode::Busy => return Err(BlobError::Throttled),
            Mode::BusyFirst(n) if before < n => return Err(BlobError::Throttled),
            Mode::Serves | Mode::OverAnswers | Mode::BusyFirst(_) => {}
        }
        let held = self
            .extents
            .iter()
            .find(|(start, bytes)| *start <= ask.start && ask.start < start + bytes.len() as u64);
        let Some((start, bytes)) = held else {
            return answer(BlobReadResponse::NotFound);
        };
        let end = start + bytes.len() as u64;
        let from = (ask.start - start) as usize;
        let more = u64::from(self.mode == Mode::OverAnswers);
        let to = (ask.start + u64::from(ask.len) + more).min(end) - start;
        answer(BlobReadResponse::Found {
            object_len: end,
            bytes: &bytes[from..to as usize],
        })
    }
}

fn body(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

fn dial(sources: Vec<(&'static str, Arc<Source>, bool)>) -> Dial {
    Box::new(move |id: &str| {
        sources
            .iter()
            .find(|(name, _, _)| *name == id)
            .map(|(_, s, same)| (Arc::clone(s) as Arc<dyn BlobPeer>, *same))
    })
}

fn read(named: &NamedPeers<'_>, start: u64, len: u64) -> BlobResult<Vec<u8>> {
    let mut out = Vec::new();
    named.get_range(
        "k",
        ByteRange::From { start, len },
        &mut [0u8; 4096],
        &mut |chunk: &[u8]| {
            out.extend_from_slice(chunk);
            Ok(())
        },
    )?;
    Ok(out)
}

fn ids(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| (*n).to_owned()).collect()
}

// docs/specs/ebs-accept AC-6
#[test]
fn a_run_is_read_across_a_sources_extents_same_zone_first() {
    let all = body(3 << 20);
    // The writer holds the blob in two extents cut at 1.5 MiB.
    let cut = 3 << 19;
    let writer = Source::holding(vec![
        (0, all[..cut].to_vec()),
        (cut as u64, all[cut..].to_vec()),
    ]);
    let near = Source::holding(vec![(0, all.clone())]);
    let counts = PeerHoldCounts::default();
    let dialed = dial(vec![
        ("w", Arc::clone(&writer), false),
        ("near", Arc::clone(&near), true),
    ]);
    let named = NamedPeers::new(&ids(&["w", "near", "gone"]), &dialed, (&counts, None));
    assert_eq!(read(&named, 0, all.len() as u64).unwrap(), all);
    assert_eq!(writer.calls.load(Ordering::Relaxed), 0, "same zone first");
    // The writer alone: its extent ends are crossed, not refused.
    let named = NamedPeers::new(&ids(&["w"]), &dialed, (&counts, None));
    assert_eq!(
        read(&named, 1_000, 2 << 20).unwrap(),
        all[1_000..(2 << 20) + 1_000]
    );
    assert!(!named.exhausted());
    // Stopped short at the 1.5 MiB cut, then carried on from it.
    assert_eq!(writer.calls.load(Ordering::Relaxed), 3);
    assert_eq!(near.calls.load(Ordering::Relaxed), 3);
    assert_eq!(counts.bytes.load(Ordering::Relaxed), 5 << 20);
    assert_eq!(counts.misses.load(Ordering::Relaxed), 0);
}

// docs/specs/ebs-accept AC-6
#[test]
fn a_failing_or_missing_source_hands_over_and_none_is_exhausted() {
    let all = body(10_000);
    let down = Source::down();
    let empty = Source::holding(Vec::new());
    let full = Source::holding(vec![(0, all.clone())]);
    let counts = PeerHoldCounts::default();
    let dialed = dial(vec![
        ("down", Arc::clone(&down), true),
        ("empty", Arc::clone(&empty), true),
        ("full", Arc::clone(&full), false),
    ]);
    let named = NamedPeers::new(&ids(&["down", "empty", "full"]), &dialed, (&counts, None));
    assert_eq!(read(&named, 0, 10_000).unwrap(), all);
    assert_eq!(read(&named, 0, 10_000).unwrap(), all);
    assert_eq!(
        down.calls.load(Ordering::Relaxed),
        1,
        "failed: not asked again"
    );
    assert_eq!(
        empty.calls.load(Ordering::Relaxed),
        2,
        "a miss is per range"
    );
    let named = NamedPeers::new(&ids(&["down", "empty"]), &dialed, (&counts, None));
    assert_eq!(read(&named, 0, 10), Err(BlobError::NotFound));
    assert!(named.exhausted());
    assert_eq!(counts.exhausted.load(Ordering::Relaxed), 1);
}

// docs/specs/ebs-accept AC-6
#[test]
fn a_sink_failure_is_never_carried_on_by_another_source() {
    let all = body(10_000);
    let one = Source::holding(vec![(0, all.clone())]);
    let two = Source::holding(vec![(0, all)]);
    let counts = PeerHoldCounts::default();
    let dialed = dial(vec![
        ("one", Arc::clone(&one), true),
        ("two", Arc::clone(&two), true),
    ]);
    let named = NamedPeers::new(&ids(&["one", "two"]), &dialed, (&counts, None));
    let got = named.get_range(
        "k",
        ByteRange::From {
            start: 0,
            len: 10_000,
        },
        &mut [0u8; 1024],
        &mut |_: &[u8]| Err(BlobError::Unavailable),
    );
    assert_eq!(got.map(|o| o.bytes), Err(BlobError::Unavailable));
    assert_eq!(two.calls.load(Ordering::Relaxed), 0, "no second source");
}

// docs/specs/ebs-accept AC-6
#[test]
fn a_busy_source_is_kept_and_one_breaking_the_protocol_is_dropped() {
    let all = body(10_000);
    let busy = Source::answering(vec![(0, all.clone())], Mode::Busy);
    let over = Source::answering(vec![(0, all.clone())], Mode::OverAnswers);
    let full = Source::holding(vec![(0, all.clone())]);
    let counts = PeerHoldCounts::default();
    let dialed = dial(vec![
        ("busy", Arc::clone(&busy), true),
        ("over", Arc::clone(&over), true),
        ("full", Arc::clone(&full), true),
    ]);
    let named = NamedPeers::new(
        &ids(&["busy", "over", "busy", "full"]),
        &dialed,
        (&counts, None),
    );
    assert_eq!(read(&named, 0, 5_000).unwrap(), all[..5_000]);
    assert_eq!(read(&named, 5_000, 5_000).unwrap(), all[5_000..]);
    assert_eq!(
        busy.calls.load(Ordering::Relaxed),
        2,
        "busy: asked again, once a range"
    );
    assert_eq!(
        over.calls.load(Ordering::Relaxed),
        1,
        "over-answered: dropped"
    );
    assert_eq!(full.calls.load(Ordering::Relaxed), 2);
    assert_eq!(counts.misses.load(Ordering::Relaxed), 3);
    assert_eq!(counts.bytes.load(Ordering::Relaxed), 10_000);
}

// docs/specs/ebs-accept AC-6
#[test]
fn a_source_busy_in_every_pass_is_asked_again_after_a_pause() {
    let all = body(10_000);
    let busy = Source::answering(vec![(0, all.clone())], Mode::BusyFirst(2));
    let counts = PeerHoldCounts::default();
    let dialed = dial(vec![("busy", Arc::clone(&busy), true)]);
    let named = NamedPeers::new(&ids(&["busy"]), &dialed, (&counts, None));
    let started = Instant::now();
    assert_eq!(read(&named, 0, 10_000).unwrap(), all);
    assert_eq!(
        busy.calls.load(Ordering::Relaxed),
        3,
        "twice busy, then read"
    );
    // Paused 20 ms, then 40 ms.
    assert!(started.elapsed() >= BUSY_PAUSE * 3);
    // Busy past every pass: busy, neither without a source nor expired,
    // with no pause after the last pass.
    let always = Source::answering(vec![(0, all)], Mode::Busy);
    let dialed = dial(vec![("always", Arc::clone(&always), true)]);
    let named = NamedPeers::new(&ids(&["always"]), &dialed, (&counts, None));
    let paused = counts.pauses.load(Ordering::Relaxed);
    let started = Instant::now();
    assert_eq!(read(&named, 0, 10), Err(BlobError::Throttled));
    assert!(started.elapsed() >= BUSY_PAUSE * 7);
    assert_eq!(
        counts.pauses.load(Ordering::Relaxed) - paused,
        u64::from(BUSY_ROUNDS),
        "no pause after the last pass"
    );
    assert!(named.busy() && !named.exhausted() && !named.expired());
    assert_eq!(
        always.calls.load(Ordering::Relaxed),
        u64::from(BUSY_ROUNDS) + 1
    );
}

// docs/specs/ebs-accept AC-6
#[test]
fn past_the_askers_deadline_no_source_is_asked() {
    let all = body(10_000);
    let full = Source::holding(vec![(0, all.clone())]);
    let counts = PeerHoldCounts::default();
    let dialed = dial(vec![("full", Arc::clone(&full), true)]);
    let named = NamedPeers::new(&ids(&["full"]), &dialed, (&counts, Some(Instant::now())));
    assert_eq!(read(&named, 0, 10), Err(BlobError::Busy));
    assert!(named.expired());
    assert_eq!(full.calls.load(Ordering::Relaxed), 0);
    // A busy source is not waited on past the deadline.
    let busy = Source::answering(vec![(0, all)], Mode::Busy);
    let dialed = dial(vec![("busy", Arc::clone(&busy), true)]);
    let until = Instant::now() + Duration::from_millis(30);
    let named = NamedPeers::new(&ids(&["busy"]), &dialed, (&counts, Some(until)));
    let paused = counts.pauses.load(Ordering::Relaxed);
    let started = Instant::now();
    assert_eq!(read(&named, 0, 10), Err(BlobError::Busy));
    // 30 ms left: one 20 ms pause at most, never the 40 ms one past it.
    assert!(counts.pauses.load(Ordering::Relaxed) - paused <= 1);
    assert!(started.elapsed() < Duration::from_millis(500));
    assert!(
        named.expired() && !named.exhausted(),
        "the deadline's doing"
    );
    assert!(
        busy.calls.load(Ordering::Relaxed) <= 2,
        "no pass past the time left"
    );
}

// docs/specs/ebs-accept AC-6
#[test]
fn the_counts_are_shown_once_a_copy_was_tried() {
    let counts = PeerHoldCounts::default();
    assert_eq!(counts.json(), None);
    counts.misses.fetch_add(2, Ordering::Relaxed);
    counts.bytes.fetch_add(7, Ordering::Relaxed);
    assert_eq!(
        counts.json().as_deref(),
        Some(r#"{"calls":0,"bytes":7,"misses":2,"exhausted":0,"pauses":0}"#)
    );
}
