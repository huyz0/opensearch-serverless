//! A name is placed in a slot map with no heap allocation. Its own binary,
//! because the counting allocator is process-wide.

use oss_format::SlotMap;
use oss_testkit::{CountingAllocator, counting_allocator};

#[global_allocator]
static ALLOC: CountingAllocator = counting_allocator();

#[test]
fn placing_a_name_allocates_nothing() {
    let mut text = String::from("9;_");
    for i in 0..1_024u32 {
        let owner = if i % 2 == 0 {
            "east-1"
        } else {
            "west-2>east-1"
        };
        text.push_str(&format!(";{}-{}={owner}", i * 16, i * 16 + 15));
    }
    let map = SlotMap::parse(&text).unwrap();
    // The harness's own threads allocate now and then; the least over
    // several runs is the lookup's alone.
    let mut least = usize::MAX;
    let mut owners = 0;
    for _ in 0..8 {
        let before = ALLOC.total_allocated();
        for name in [
            "acme_logs",
            ".ds-globex_m-2026.12.30-000002",
            "initech",
            "x",
        ] {
            owners += map.place_name(name).map_or(0, |p| p.owner.len());
        }
        least = least.min(ALLOC.total_allocated() - before);
    }
    assert!(owners > 0);
    assert_eq!(least, 0, "placing a name allocated");
}
