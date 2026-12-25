//! Nested aggregation results reserve memory in proportion to what they
//! decode, not to the counts they declare: each level's count is checked
//! against nearly the same bytes left. Its own binary, because the
//! counting allocator is process-wide.

use oss_stock_wire::Error;
use oss_stock_wire::aggs::{InternalAggregations, MAX_DEPTH};
use oss_testkit::{CountingAllocator, PeakWindow, counting_allocator};
use oss_transport::WireError;
use oss_transport::stream::Input;

#[global_allocator]
static ALLOC: CountingAllocator = counting_allocator();

fn vint(out: &mut Vec<u8>, mut value: u32) {
    while value >= 0x80 {
        out.push(u8::try_from(value & 0x7f).unwrap() | 0x80);
        value >>= 7;
    }
    out.push(u8::try_from(value).unwrap());
}

const SIZE: usize = 1 << 20;

#[test]
fn nested_results_hold_memory_in_proportion_to_the_input() {
    // Each level declares as many results as the bytes left allow, the
    // first a filter whose sub-aggregations are the next level.
    let mut bytes = Vec::new();
    for _ in 0..MAX_DEPTH {
        let declared = (SIZE - bytes.len()) / 3 - 8;
        vint(&mut bytes, u32::try_from(declared).unwrap());
        bytes.extend_from_slice(b"\x06filter\x01a\xff\x01");
    }
    bytes.resize(SIZE, 0);
    let window = PeakWindow::start(&ALLOC);
    let read = InternalAggregations::read(&mut Input::new(&bytes));
    let held = window.peak_bytes();
    // The read reaches the bound rather than failing early on a count.
    assert!(
        matches!(
            read,
            Err(Error::Wire(WireError::Malformed {
                reason: "results nest too deep",
                ..
            }))
        ),
        "{read:?}"
    );
    assert!(held < SIZE.saturating_mul(4), "results held {held} bytes");
}
