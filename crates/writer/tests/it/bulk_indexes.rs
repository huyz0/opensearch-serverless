//! The index lookups a charged bulk remembers are held with its items, and
//! can fill its body as they can.

// ARITH: test counts and sizes are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use oss_writer::bulk::{IndexInfo, Item};

use super::bulk_charged::{Held, held};
use super::bulk_items::doc;

/// 200 operations, each naming another index with a 200-byte name: the
/// even ones exist (their names begin with `i`), the odd ones are missing.
fn many_indexes() -> (Vec<String>, String) {
    let names: Vec<String> = (0..200)
        .map(|n| {
            let first = if n % 2 == 0 { 'i' } else { 'm' };
            format!("{first}{}{n}", "x".repeat(200))
        })
        .collect();
    let body = names.iter().map(|name| doc(name, "1")).collect();
    (names, body)
}

#[test]
fn each_index_a_request_names_is_held_with_its_items() {
    // The lookups remembered grow with the request, as its items do.
    let (names, body) = many_indexes();
    let Held {
        items,
        holds,
        indexes,
        ..
    } = held(&body, 4096, usize::MAX);
    let items = items.unwrap();
    // Each name is a key; each index found holds its name and uuid ("u") too.
    let keys: usize = names.iter().map(String::len).sum();
    let found: usize = names
        .iter()
        .filter(|n| n.starts_with('i'))
        .map(|n| n.len() + 1)
        .sum();
    // A table holds at least a slot and a control byte an entry, and a group.
    let slot = std::mem::size_of::<(String, Option<IndexInfo>)>() + 1;
    let least = keys + found + names.len() * slot + 16;
    assert!(indexes >= least, "{indexes} < {least}");
    // And at most twice the buckets seven eighths full would need.
    let most = keys + found + 2 * (names.len() * 8 / 7 + 1) * slot + 16;
    assert!(indexes <= most, "{indexes} > {most}");
    let texts: usize = items.iter().map(Item::held_bytes).sum();
    assert_eq!(
        holds.last().copied(),
        Some(items.capacity() * std::mem::size_of::<Item>() + texts + indexes)
    );
}

#[test]
fn the_indexes_a_request_names_can_fill_its_body() {
    let (names, body) = many_indexes();
    let whole = held(&body, 4096, usize::MAX).items.unwrap();
    let texts: usize = whole.iter().map(Item::held_bytes).sum();
    let listed = whole.capacity() * std::mem::size_of::<Item>() + texts;
    // Room for every item and its texts and half the names, not every index.
    let limit = listed + names.iter().map(String::len).sum::<usize>() / 2;
    let Held { items, answer, .. } = held(&body, 4096, limit);
    let items = items.unwrap();
    assert!(items.len() < 200, "{}", items.len());
    let answer = answer.unwrap();
    let refused = answer["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["index"]["status"] == 429)
        .count();
    assert!(refused > 0, "{answer}");
    assert_eq!(items.len() + refused, 200, "{answer}");
}
