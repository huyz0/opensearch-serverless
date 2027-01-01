//! The iteration order of a Java `HashSet<Index>`, where an outcome
//! depends on it: the order tombstones are added in, and the order a
//! refusal names indices in.
//!
//! Ported from `java.util.HashMap` (OpenJDK 21) as `HashSet` uses it: a
//! table sized at construction, doubled once it holds more than three
//! quarters of its buckets; a key's bucket is its spread `hashCode`
//! masked to the table, and keys in one bucket keep their insertion order
//! (a resize splits a bucket without reordering it). A ninth key in one
//! bucket of a table under 64 doubles the table (`treeifyBin`), as Java
//! does. A ninth key in one bucket of a table of 64 or more turns the
//! bucket into a tree, whose order is not modelled: the port keeps that
//! bucket in insertion order, which needs nine indices with the same low
//! six bits of hash in one request of at least 48.

use oss_stock_cluster_state::customs::common::Index;

/// `String.hashCode`: over the UTF-16 code units.
fn string_hash(s: &str) -> i32 {
    s.encode_utf16().fold(0i32, |h, unit| {
        h.wrapping_mul(31).wrapping_add(i32::from(unit))
    })
}

/// `Index.hashCode`: `31 * name.hashCode() + uuid.hashCode()`.
fn index_hash(index: &Index) -> i32 {
    string_hash(&index.name)
        .wrapping_mul(31)
        .wrapping_add(string_hash(&index.uuid))
}

/// `HashMap.hash`: the high half folded into the low half.
fn spread(h: i32) -> u32 {
    let h = h.cast_unsigned();
    h ^ (h >> 16)
}

/// `TREEIFY_THRESHOLD`: a bucket holding this many keys is treeified
/// when one more is added.
const TREEIFY_THRESHOLD: usize = 8;

/// `MIN_TREEIFY_CAPACITY`: below it, `treeifyBin` doubles the table.
const MIN_TREEIFY_CAPACITY: usize = 64;

/// `spread(hash)` masked to a table of `table` buckets.
fn bucket(spread: u32, table: usize) -> usize {
    usize::try_from(spread).unwrap_or(usize::MAX) & table.saturating_sub(1)
}

/// The table after `spreads` are put in order into a `HashMap` of initial
/// capacity `capacity` (`tableSizeFor`): each put that fills a bucket past
/// [`TREEIFY_THRESHOLD`] in a table under [`MIN_TREEIFY_CAPACITY`] doubles
/// it, then each put that leaves more than three quarters of the buckets
/// used doubles it (`threshold = (int) (table * 0.75f)`, exact for powers
/// of two).
fn final_table(capacity: usize, spreads: &[u32]) -> usize {
    let mut table = capacity.max(1).next_power_of_two();
    for (put, &hash) in spreads.iter().enumerate() {
        let target = bucket(hash, table);
        let before = spreads[..put]
            .iter()
            .filter(|&&h| bucket(h, table) == target)
            .count();
        if before >= TREEIFY_THRESHOLD && table < MIN_TREEIFY_CAPACITY {
            table = table.saturating_mul(2);
        }
        if put.saturating_add(1) > table.saturating_mul(3) / 4 {
            table = table.saturating_mul(2);
        }
    }
    table
}

/// `indices` in the order a `HashSet` built with `new HashSet<>(capacity)`
/// and filled with them in order iterates, repeats dropped.
pub(crate) fn set_order(indices: &[Index], capacity: usize) -> Vec<Index> {
    // ALLOC: the distinct indices of one request, which the state bounds.
    let mut distinct: Vec<Index> = Vec::with_capacity(indices.len());
    for index in indices {
        if !distinct.contains(index) {
            distinct.push(index.clone());
        }
    }
    // ALLOC: one hash per distinct index.
    let spreads: Vec<u32> = distinct.iter().map(|i| spread(index_hash(i))).collect();
    let table = final_table(capacity, &spreads);
    // A stable sort keeps insertion order within a bucket.
    distinct.sort_by_cached_key(|i| bucket(spread(index_hash(i)), table));
    distinct
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(name: &str, uuid: &str) -> Index {
        Index {
            name: name.to_owned(),
            uuid: uuid.to_owned(),
        }
    }

    #[test]
    fn hashes_match_java() {
        // "logs".hashCode() and Index("a", "b").hashCode() in Java.
        assert_eq!(string_hash("logs"), 3_327_407);
        assert_eq!(string_hash(""), 0);
        assert_eq!(index_hash(&index("a", "b")), 97 * 31 + 98);
        // UTF-16 units, not bytes or chars.
        assert_eq!(string_hash("é"), 233);
        assert_eq!(string_hash("𝄞"), 0xD834 * 31 + 0xDD1E);
    }

    /// `n` hashes in distinct buckets of every table up to 64.
    fn spread_out(n: u32) -> Vec<u32> {
        (0..n).collect()
    }

    #[test]
    fn tables_grow_past_three_quarters() {
        assert_eq!(final_table(0, &[]), 1);
        assert_eq!(final_table(0, &spread_out(1)), 2);
        assert_eq!(final_table(2, &spread_out(2)), 4);
        assert_eq!(final_table(16, &spread_out(12)), 16);
        assert_eq!(final_table(16, &spread_out(13)), 32);
        assert_eq!(final_table(21, &spread_out(21)), 32);
        assert_eq!(final_table(21, &spread_out(25)), 64);
    }

    #[test]
    fn a_ninth_key_in_one_bucket_doubles_a_small_table() {
        // Keys 16 apart share a bucket of 16, and of 32 every other one.
        let crowded: Vec<u32> = (0..9).map(|k| k * 16).collect();
        assert_eq!(final_table(9, &crowded[..8]), 16);
        assert_eq!(final_table(9, &crowded), 32);
        // In a table of 64 the bucket becomes a tree instead.
        let wide: Vec<u32> = (0..9).map(|k| k * 64).collect();
        assert_eq!(final_table(64, &wide), 64);
        // Nine keys spread over buckets grow nothing.
        assert_eq!(final_table(9, &spread_out(9)), 16);
    }

    #[test]
    fn order_is_by_bucket_then_insertion_without_repeats() {
        let a = index("a", "");
        let b = index("b", "");
        // "a" hashes to 97 * 31 = 3007, "b" to 3038: buckets 15 and 14 of 16.
        assert_eq!(
            set_order(&[a.clone(), b.clone(), a.clone()], 16),
            vec![b.clone(), a.clone()]
        );
        // "Aa" and "BB" hash alike, so they share a bucket in insertion order.
        let (aa, bb) = (index("Aa", ""), index("BB", ""));
        assert_eq!(
            set_order(&[bb.clone(), aa.clone()], 16),
            vec![bb.clone(), aa.clone()]
        );
        assert_eq!(set_order(&[aa.clone(), bb.clone()], 16), vec![aa, bb]);
        // Two keys grow a table of 1 to 4: buckets 3 and 2.
        assert_eq!(set_order(&[a.clone(), b.clone()], 1), vec![b, a]);
    }
}
