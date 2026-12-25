//! The order a Java `HashMap<String, _>` iterates in, so a body lists
//! indices and nodes as a Java node that read the same state lists them.
//!
//! A map filled by `put` from an empty default map has a table of 16
//! buckets, doubled whenever its size passes three quarters of the table.
//! It iterates bucket by bucket, and a bucket in the order its keys were put.

/// `String.hashCode`, over UTF-16 code units.
fn string_hash(s: &str) -> i32 {
    s.encode_utf16().fold(0_i32, |h, unit| {
        h.wrapping_mul(31).wrapping_add(i32::from(unit))
    })
}

/// `HashMap.hash`: the high half folded into the low half.
fn spread(h: i32) -> u32 {
    let h = h as u32;
    h ^ (h >> 16)
}

/// The table size after `len` puts into a default `HashMap`.
fn table(len: usize) -> usize {
    let mut size = 16_usize;
    while len.saturating_mul(4) > size.saturating_mul(3) {
        size = size.saturating_mul(2);
    }
    size
}

/// The positions of `keys`, put in this order into a default `HashMap`,
/// in the order the map iterates them.
pub(crate) fn order<K: AsRef<str>>(keys: &[K]) -> Vec<usize> {
    let mask = table(keys.len()).saturating_sub(1);
    // ALLOC: one position a key.
    let mut positions: Vec<usize> = (0..keys.len()).collect();
    positions.sort_by_key(|&i| spread(string_hash(keys[i].as_ref())) as usize & mask);
    positions
}

#[cfg(test)]
mod tests {
    use super::{order, string_hash, table};

    #[test]
    fn hashes_and_tables_are_javas() {
        // "hello".hashCode() and "".hashCode(), as Java computes them.
        assert_eq!(string_hash("hello"), 99_162_322);
        assert_eq!(string_hash(""), 0);
        assert_eq!(string_hash("polygenelubricants"), i32::MIN);
        assert_eq!(
            (table(0), table(12), table(13), table(24), table(25)),
            (16, 16, 32, 32, 64)
        );
    }

    #[test]
    fn keys_in_one_bucket_keep_the_order_they_were_put_in() {
        // "Aa" and "BB" share a hash.
        assert_eq!(order(&["BB", "Aa"]), vec![0, 1]);
        assert_eq!(order(&["Aa", "BB"]), vec![0, 1]);
        // "b" (98) is bucket 2 and "a" (97) bucket 1.
        assert_eq!(order(&["b", "a"]), vec![1, 0]);
    }

    #[test]
    fn grown_tables_iterate_as_javas_hash_map() {
        // `new HashMap<>()` filled with "logs-" + (i * 7919 % 1000) in
        // order of i, then `values()`, printed by Java 21.
        let java: [(usize, &[usize]); 3] = [
            (13, &[2, 11, 3, 6, 4, 7, 0, 5, 8, 12, 9, 10, 1]),
            (
                30,
                &[
                    2, 27, 3, 22, 6, 25, 28, 4, 23, 7, 0, 26, 21, 29, 5, 8, 12, 9, 24, 10, 13, 16,
                    11, 14, 17, 15, 18, 19, 20, 1,
                ],
            ),
            (
                100,
                &[
                    74, 43, 3, 6, 82, 85, 42, 0, 45, 88, 48, 5, 8, 37, 84, 47, 24, 10, 91, 51, 11,
                    54, 14, 17, 93, 96, 56, 99, 59, 19, 62, 22, 65, 25, 28, 21, 67, 70, 12, 30, 86,
                    49, 33, 76, 79, 39, 72, 35, 78, 2, 81, 41, 44, 87, 90, 4, 7, 50, 83, 46, 89, 9,
                    53, 13, 16, 92, 95, 52, 55, 58, 15, 18, 94, 97, 57, 60, 36, 20, 73, 64, 27, 63,
                    23, 66, 69, 26, 29, 68, 32, 75, 38, 71, 31, 34, 61, 77, 80, 40, 98, 1,
                ],
            ),
        ];
        for (n, expected) in java {
            let keys: Vec<String> = (0..n)
                .map(|i| format!("logs-{}", i * 7919 % 1000))
                .collect();
            assert_eq!(order(&keys), expected, "{n} keys");
        }
    }
}
