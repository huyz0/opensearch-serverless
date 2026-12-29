//! The production comparator borrows JSON values and fits the reserved reference arrays.

// ARITH: generated test objects have at most4096 members and eight wrapper levels.
#![allow(clippy::arithmetic_side_effects)]

use oss_doc::mapping::json::{self, Json};
use oss_testkit::{CountingAllocator, PeakWindow, counting_allocator};

#[path = "../src/mapping/knn_template_compare.rs"]
mod compare;

#[global_allocator]
static ALLOC: CountingAllocator = counting_allocator();

fn object(width: usize, depth: usize, arrays: bool) -> Vec<(String, Json)> {
    let mut text = String::from("{");
    for i in 0..width {
        if i > 0 {
            text.push(',');
        }
        text.push_str(&format!("\"k{i:05}\":{i}"));
    }
    text.push('}');
    for _ in 0..depth {
        text = if arrays {
            format!("{{\"nested\":[{text}]}}")
        } else {
            format!("{{\"nested\":{text}}}")
        };
    }
    let Json::Obj(members) = json::parse(text.as_bytes()).unwrap() else {
        panic!("object")
    };
    members
}

fn reverse_members(value: &mut Json) {
    match value {
        Json::Obj(members) => {
            members.reverse();
            for (_, value) in members {
                reverse_members(value);
            }
        }
        Json::Arr(values) => values.iter_mut().for_each(reverse_members),
        _ => {}
    }
}

fn members(raw: &[u8]) -> Vec<(String, Json)> {
    let Json::Obj(members) = json::parse(raw).unwrap() else {
        panic!("object")
    };
    members
}

#[test]
fn wide_and_deep_comparisons_fit_the_caller_reservation() {
    for (width, depth, arrays) in [
        (0, 0, false),
        (1, 1, false),
        (16, 2, false),
        (256, 4, false),
        (4096, 8, false),
        (0, 0, true),
        (1, 1, true),
        (16, 2, true),
        (256, 4, true),
        (4096, 8, true),
    ] {
        let a = object(width, depth, arrays);
        let mut b = a.clone();
        b.reverse();
        for (_, value) in &mut b {
            reverse_members(value);
        }
        let bound = compare::comparison_bytes(&a).saturating_add(compare::comparison_bytes(&b));
        // The reading is an upper bound: another thread of the process that
        // frees memory between the padding and the window's start lowers the
        // baseline under the old maximum (96 bytes failed the empty case once,
        // under coverage). The least of three readings is still an upper bound.
        let mut peak = usize::MAX;
        for _ in 0..3 {
            // Keep the baseline above the allocator's previous high-water mark;
            // PeakWindow otherwise conservatively includes fixture construction.
            let padding = vec![
                0u8;
                ALLOC
                    .max_allocated()
                    .saturating_sub(ALLOC.allocated())
                    .saturating_add(4096)
            ];
            std::hint::black_box(&padding);
            let window = PeakWindow::start(&ALLOC);
            let same = compare::equivalent(&a, &b);
            peak = peak.min(window.peak_bytes());
            assert!(same);
            drop(padding);
            if peak <= bound {
                break;
            }
        }
        assert!(
            peak <= bound,
            "{width}/{depth}: peak{peak} exceeds reserved{bound}"
        );
    }
    let a = members(br#"{"items":[{"x":1,"y":2},{"x":3,"y":4}]}"#);
    let b = members(br#"{"items":[{"y":2,"x":1},{"y":4,"x":3}]}"#);
    assert!(
        compare::equivalent(&a, &b),
        "objects inside arrays may reorder members"
    );
    for other in [
        br#"{"items":[{"x":3,"y":4},{"x":1,"y":2}]}"#.as_slice(),
        br#"{"items":[{"x":1,"y":2}]}"#.as_slice(),
        br#"{"items":[{"x":1,"y":2},{"x":3,"y":4},{"x":5,"y":6}]}"#.as_slice(),
    ] {
        let other = members(other);
        assert!(!compare::equivalent(&a, &other));
        assert!(!compare::equivalent(&other, &a));
    }
}
