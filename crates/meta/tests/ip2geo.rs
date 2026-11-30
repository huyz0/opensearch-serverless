//! The ip2geo range table against a linear scan.

// ARITH: test data is built from bounded random values and small indexes.
#![allow(clippy::arithmetic_side_effects)]

use oss_meta::ip2geo::*;

const V4: Layout = Layout {
    family: Family::V4,
    payload: 2,
};
const V6: Layout = Layout {
    family: Family::V6,
    payload: 2,
};

/// A deterministic xorshift, so a run is repeatable.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

type Ranges = Vec<(u128, u128, [u8; 2])>;

fn build(layout: Layout, ranges: &Ranges) -> (Vec<u8>, Vec<u8>) {
    let mut table = TableBuilder::new(layout);
    let mut records = Vec::new();
    for (s, e, p) in ranges {
        table
            .push(*s, *e, p, &mut |c| records.extend_from_slice(c))
            .expect("push");
    }
    let index = table.finish(&mut |c| records.extend_from_slice(c));
    (index, records)
}

fn lookup(index: &Index, records: &[u8], addr: u128) -> Option<Vec<u8>> {
    let span = index.span(addr);
    let (from, len) = span.bytes(&index.layout());
    let (from, len) = (
        usize::try_from(from).unwrap(),
        usize::try_from(len).unwrap(),
    );
    index
        .find(addr, span, &records[from..from + len])
        .expect("find")
        .map(<[u8]>::to_vec)
}

fn scan(ranges: &Ranges, addr: u128) -> Option<Vec<u8>> {
    ranges
        .iter()
        .find(|(s, e, _)| *s <= addr && addr <= *e)
        .map(|(_, _, p)| p.to_vec())
}

fn random_ranges(rng: &mut Rng, family: Family, n: usize) -> Ranges {
    let top = family.max();
    let mut out = Ranges::new();
    let mut at: u128 = u128::from(rng.next() % 1000);
    for i in 0..n {
        // Gaps and lengths of every size, so ranges cross prefixes.
        let gap = u128::from(rng.next() % 3) * u128::from(rng.next() % 200_000);
        let len = u128::from(rng.next() % 5) * u128::from(rng.next() % 300_000);
        let (start, end) = match family {
            Family::V4 => (
                at.saturating_add(gap),
                at.saturating_add(gap).saturating_add(len),
            ),
            Family::V6 => {
                let s = at.saturating_add(gap) << 80;
                (s, s.saturating_add(len << 80))
            }
        };
        if end > top || start > end {
            break;
        }
        out.push((start, end, [i as u8, (i >> 8) as u8]));
        at = match family {
            Family::V4 => end.saturating_add(1),
            Family::V6 => (end >> 80).saturating_add(1),
        };
    }
    out
}

#[test]
fn a_lookup_equals_a_linear_scan_for_both_families() {
    for (layout, seed) in [(V4, 7u64), (V6, 11)] {
        let mut rng = Rng(seed);
        let ranges = random_ranges(&mut rng, layout.family, 4_000);
        assert!(ranges.len() > 1_000, "{}", ranges.len());
        let (index, records) = build(layout, &ranges);
        let index = Index::parse(&index).expect("parse");
        assert_eq!(index.count(), ranges.len() as u64);
        assert_eq!(records.len(), ranges.len() * layout.record_len());
        for (s, e, _) in &ranges {
            for addr in [
                *s,
                *e,
                s.saturating_sub(1),
                e.saturating_add(1),
                s + (e - s) / 2,
            ] {
                if addr <= layout.family.max() {
                    assert_eq!(
                        lookup(&index, &records, addr),
                        scan(&ranges, addr),
                        "{addr}"
                    );
                }
            }
        }
        for _ in 0..3_000 {
            let addr = match layout.family {
                Family::V4 => u128::from(rng.next() % (1 << 32)),
                Family::V6 => u128::from(rng.next()) << 64,
            };
            assert_eq!(
                lookup(&index, &records, addr),
                scan(&ranges, addr),
                "{addr}"
            );
        }
    }
}

#[test]
fn the_edges_of_a_range_are_in_and_its_neighbours_are_out() {
    let ranges: Ranges = vec![(10, 20, [1, 1]), (22, 22, [2, 2]), (65_536, 70_000, [3, 3])];
    let (index, records) = build(V4, &ranges);
    let index = Index::parse(&index).expect("parse");
    let got = |a| lookup(&index, &records, a);
    assert_eq!(got(9), None);
    assert_eq!(got(10), Some(vec![1, 1]));
    assert_eq!(got(20), Some(vec![1, 1]));
    assert_eq!(got(21), None);
    assert_eq!(got(22), Some(vec![2, 2]));
    assert_eq!(got(23), None);
    // The next prefix: its span starts at the last record of the one before.
    assert_eq!(got(65_535), None);
    assert_eq!(got(65_536), Some(vec![3, 3]));
    assert_eq!(got(70_000), Some(vec![3, 3]));
    assert_eq!(got(70_001), None);
    assert_eq!(got(u128::from(u32::MAX)), None);
}

#[test]
fn a_range_spanning_prefixes_is_found_in_a_prefix_it_does_not_start_in() {
    let ranges: Ranges = vec![(5, 0x30_0000, [9, 9])];
    let (index, records) = build(V4, &ranges);
    let index = Index::parse(&index).expect("parse");
    assert_eq!(lookup(&index, &records, 0x20_0000), Some(vec![9, 9]));
    assert_eq!(lookup(&index, &records, 0x30_0001), None);
}

#[test]
fn an_empty_table_finds_nothing() {
    let (index, records) = build(V6, &Ranges::new());
    let index = Index::parse(&index).expect("parse");
    assert_eq!(index.count(), 0);
    assert_eq!(lookup(&index, &records, 5), None);
}

#[test]
fn the_index_is_small_and_records_stream_out_in_chunks() {
    let layout = Layout {
        family: Family::V4,
        payload: 1000,
    };
    let mut table = TableBuilder::new(layout);
    let mut sizes = Vec::new();
    let payload = vec![7u8; 1000];
    for i in 0..3_000u128 {
        table
            .push(i * 10, i * 10 + 5, &payload, &mut |c| sizes.push(c.len()))
            .expect("push");
    }
    let index = table.finish(&mut |c| sizes.push(c.len()));
    assert!(index.len() <= 512 * 1024, "{}", index.len());
    assert!(sizes.len() >= 3, "{sizes:?}");
    assert!(
        sizes.iter().all(|n| *n <= (1 << 20) + layout.record_len()),
        "{sizes:?}"
    );
    assert_eq!(sizes.iter().sum::<usize>(), 3_000 * layout.record_len());
}

#[test]
fn a_bad_range_or_payload_is_refused_with_its_reason() {
    let mut table = TableBuilder::new(V4);
    let mut sink = |_: &[u8]| {};
    let err = |r: Result<(), TableError>| r.unwrap_err().to_string();
    assert_eq!(
        err(table.push(5, 4, &[0, 0], &mut sink)),
        "bad range: a range ends before it starts"
    );
    assert_eq!(
        err(table.push(0, 1 << 32, &[0, 0], &mut sink)),
        "bad range: an address is outside the family"
    );
    assert_eq!(
        err(table.push(1, 2, &[0], &mut sink)),
        "payload is 1 bytes, the layout holds 2"
    );
    table.push(10, 20, &[0, 0], &mut sink).expect("first");
    for start in [20, 15, 10] {
        assert_eq!(
            err(table.push(start, 30, &[0, 0], &mut sink)),
            "bad range: a range starts at or before the end of the one before"
        );
    }
    table.push(21, 30, &[0, 0], &mut sink).expect("adjacent");
}

#[test]
fn a_damaged_index_or_span_is_refused() {
    let (index, records) = build(V4, &vec![(1, 2, [1, 1])]);
    let msg = |b: &[u8]| Index::parse(b).unwrap_err().to_string();
    assert_eq!(
        msg(&index[1..]),
        "corrupt table: the index is not the expected length"
    );
    let mut bad = index.clone();
    bad[0] = b'X';
    assert_eq!(
        msg(&bad),
        "corrupt table: the index has the wrong magic or version"
    );
    let mut bad = index.clone();
    bad[4] = 9;
    assert_eq!(
        msg(&bad),
        "corrupt table: the index has the wrong magic or version"
    );
    let mut bad = index.clone();
    bad[5] = 5;
    assert_eq!(
        msg(&bad),
        "corrupt table: the index names no address family"
    );
    let mut bad = index.clone();
    bad[8] = 9;
    assert_eq!(
        msg(&bad),
        "corrupt table: the index does not end at the record count"
    );
    let mut bad = index.clone();
    let at = 16 + 4 * 3;
    bad[at] = 200;
    assert_eq!(msg(&bad), "corrupt table: the index offsets go backwards");
    let parsed = Index::parse(&index).expect("parse");
    let span = parsed.span(1);
    let err = parsed.find(1, span, &records[1..]).unwrap_err();
    assert_eq!(
        err.to_string(),
        "corrupt table: the records are not the span's length"
    );
}
