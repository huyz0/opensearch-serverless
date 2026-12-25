//! Nested search messages reserve memory in proportion to what they decode,
//! not to the counts they declare: a reader checks a count against the bytes
//! left, but each nested level checks against nearly the same bytes. Its
//! own binary, because the counting allocator is process-wide.

use oss_stock_wire::search::{Explanation, MAX_DEPTH, SearchHits, SearchSource};
use oss_testkit::{CountingAllocator, PeakWindow, counting_allocator};
use oss_transport::stream::Input;

#[global_allocator]
static ALLOC: CountingAllocator = counting_allocator();

/// A vint.
fn vint(out: &mut Vec<u8>, mut value: u32) {
    while value >= 0x80 {
        out.push(u8::try_from(value & 0x7f).unwrap() | 0x80);
        value >>= 7;
    }
    out.push(u8::try_from(value).unwrap());
}

/// The most bytes held at once while `read` runs on `input`, past what was
/// live before (an upper bound: the counter is process-wide).
fn peak(input: &[u8], read: impl FnOnce(&[u8])) -> usize {
    let window = PeakWindow::start(&ALLOC);
    read(input);
    window.peak_bytes()
}

const SIZE: usize = 1 << 20;

#[test]
fn nested_readers_hold_memory_in_proportion_to_the_input() {
    // Explanations: each level a match with an empty description, declaring
    // as many details as the bytes left allow, the first of which is the
    // next level.
    let mut explanation = Vec::new();
    for level in 0..MAX_DEPTH {
        explanation.extend_from_slice(&[1, 0]);
        let left = SIZE.saturating_sub(level.saturating_mul(6));
        vint(&mut explanation, u32::try_from(left / 4).unwrap());
    }
    explanation.resize(SIZE, 0);
    let held = peak(&explanation, |bytes| {
        let _ = Explanation::read(&mut Input::new(bytes), 0);
    });
    assert!(
        held < SIZE.saturating_mul(4),
        "explanations held {held} bytes"
    );

    // Hits: each level declares as many hits as the bytes left allow, the
    // first of which holds the next level as its inner hits.
    let mut hits = Vec::new();
    for _ in 0..MAX_DEPTH {
        hits.extend_from_slice(&[0, 0x7f, 0xc0, 0, 0]);
        vint(&mut hits, u32::try_from(SIZE / 32).unwrap());
        hits.extend_from_slice(&[0x7f, 0xc0, 0, 0]);
        hits.extend_from_slice(&[0xff; 4]);
        hits.push(0);
        hits.extend_from_slice(&[0xff; 8]);
        hits.extend_from_slice(&[3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        hits.extend_from_slice(&[1, 1, b'i']);
    }
    hits.resize(SIZE, 0);
    let held = peak(&hits, |bytes| {
        let _ = SearchHits::read(&mut Input::new(bytes));
    });
    assert!(held < SIZE.saturating_mul(4), "hits held {held} bytes");
}

/// The 19 option bytes of a highlighter with nothing set.
const NO_OPTIONS: [u8; 19] = [0, 0, 0, 0, 0, 0, 0, 0, 2, 2, 0, 0, 0, 0, 0, 0, 0, 2, 0];

#[test]
fn a_source_of_tiny_hit_shaping_items_holds_little() {
    // A source whose highlight declares 40,000 fields of 22 bytes each, then
    // its docvalue fields: each decodes to hundreds of bytes for its few.
    let fields = 40_000_u32;
    let mut source = vec![0, 2, 0, 0, 0, 0, 1];
    source.extend_from_slice(&NO_OPTIONS);
    source.extend_from_slice(&[0, 0]);
    vint(&mut source, fields);
    for _ in 0..fields {
        source.extend_from_slice(&NO_OPTIONS);
        source.extend_from_slice(&[1, b'f', 0, 0]);
    }
    source.resize(SIZE, 0);
    let mut refused = false;
    let held = peak(&source, |bytes| {
        refused = SearchSource::read(&mut Input::new(bytes)).is_err();
    });
    assert!(held < SIZE.saturating_mul(4), "a source held {held} bytes");
    assert!(refused, "40,000 highlight fields pass the item cap");
}
