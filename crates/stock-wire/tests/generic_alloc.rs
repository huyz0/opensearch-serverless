//! Nested generic values reserve memory in proportion to what they decode,
//! not to the counts they declare. Its own binary, because the counting
//! allocator is process-wide.

use oss_stock_wire::GenericValue;
use oss_stock_wire::generic::MAX_DEPTH;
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

const SIZE: usize = 1 << 20;

#[test]
fn nested_lists_and_maps_hold_memory_in_proportion_to_the_input() {
    for (tag, key) in [(7_u8, false), (10, true)] {
        // Each level a list (or a map with a one-char key), declaring as many
        // items as the bytes left allow, the first of which is the next level.
        let mut bytes = Vec::new();
        for _ in 0..MAX_DEPTH {
            bytes.push(tag);
            vint(&mut bytes, u32::try_from(SIZE / 4).unwrap());
            if key {
                bytes.extend_from_slice(&[1, b'k']);
            }
        }
        // Then a type id stock does not read, so decoding stops there and
        // what is held is what was reserved.
        bytes.resize(SIZE, 0x70);
        let window = PeakWindow::start(&ALLOC);
        let _ = GenericValue::read(&mut Input::new(&bytes));
        let held = window.peak_bytes();
        assert!(
            held < SIZE.saturating_mul(4),
            "type {tag} held {held} bytes"
        );
    }
}
