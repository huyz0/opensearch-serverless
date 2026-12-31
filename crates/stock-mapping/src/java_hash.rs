//! Java's `String.hashCode` and `HashMap` iteration order, where Java
//! writes or checks the entries of a `HashMap` in that order.
//!
//! Within a bucket entries keep their insertion order. A bucket Java turns
//! into a tree (over eight entries in a table of 64 or more) iterates in
//! another order, which is not modelled: such a map is refused.

use crate::error::{Failure, Result};

/// `String.hashCode` over the UTF-16 code units.
pub(crate) fn string_hash(s: &str) -> i32 {
    s.encode_utf16()
        .fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(i32::from(c)))
}

/// `HashMap.hash`: the high half folded into the low.
fn spread(s: &str) -> u32 {
    let h = string_hash(s).cast_unsigned();
    h ^ (h >> 16)
}

/// The table size of `new HashMap<>(map)` over `n` entries before any is
/// put: the power of two at least `ceil(n / 0.75)`.
fn copy_table(n: usize) -> usize {
    n.saturating_mul(4).div_ceil(3).max(1).next_power_of_two()
}

/// Puts `keys` in order into a table of size `table`, as `putVal` does:
/// a bucket reaching nine entries in a table under 64 doubles it
/// (`treeifyBin`), and so does passing three quarters full. Answers the
/// final table size, or `None` once a bucket becomes a tree.
fn table_after(keys: &[u32], mut table: usize) -> Option<usize> {
    // ALLOC: one count per bucket, the table at most twice the keys.
    let mut counts = vec![0usize; table];
    for (size, &h) in keys.iter().enumerate() {
        let bucket = h as usize & table.saturating_sub(1);
        counts[bucket] = counts[bucket].saturating_add(1);
        if counts[bucket] > 8 {
            if table >= 64 {
                return None;
            }
            table = table.saturating_mul(2);
            counts = recount(&keys[..=size], table);
        }
        if size >= (table / 4).saturating_mul(3) {
            table = table.saturating_mul(2);
            counts = recount(&keys[..=size], table);
        }
    }
    Some(table)
}

fn recount(keys: &[u32], table: usize) -> Vec<usize> {
    // ALLOC: one count per bucket, the table at most twice the keys.
    let mut counts = vec![0usize; table];
    for &h in keys {
        let bucket = h as usize & table.saturating_sub(1);
        counts[bucket] = counts[bucket].saturating_add(1);
    }
    counts
}

/// How the map is built: `new HashMap<>(map)` of the entries, or
/// `new HashMap<>()` with each put.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Built {
    Copy,
    Puts,
}

/// Sorts `items` (given in insertion order) as the `HashMap` built so
/// iterates them: by bucket of the final table, then insertion order.
///
/// # Errors
///
/// A refusal when a bucket would become a tree.
pub(crate) fn order<T>(items: &mut [(String, T)], built: Built) -> Result<()> {
    // ALLOC: one hash per entry.
    let hashes: Vec<u32> = items.iter().map(|(k, _)| spread(k)).collect();
    let start = match built {
        Built::Copy => copy_table(items.len()),
        Built::Puts => 16,
    };
    let Some(table) = table_after(&hashes, start) else {
        return Err(Failure::unsupported(
            "names so many of which share a hash that Java keeps them in a tree",
        ));
    };
    let mask = u32::try_from(table.saturating_sub(1)).unwrap_or(u32::MAX);
    items.sort_by_key(|(k, _)| spread(k) & mask);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_hash_matches_java() {
        assert_eq!(string_hash(""), 0);
        assert_eq!(string_hash("a"), 97);
        assert_eq!(string_hash("hello"), 99_162_322);
        // Overflows wrap as Java's int does.
        assert_eq!(string_hash("polygenelubricants"), i32::MIN);
        // UTF-16 units: a supplementary character is two.
        assert_eq!(string_hash("\u{1F600}"), 0xD83D * 31 + 0xDE00);
    }

    fn keys(items: &[(String, ())]) -> Vec<&str> {
        items.iter().map(|(k, _)| k.as_str()).collect()
    }

    fn items(names: &str) -> Vec<(String, ())> {
        names.split(' ').map(|k| (k.to_owned(), ())).collect()
    }

    #[test]
    fn tables_grow_as_java_does() {
        assert_eq!(copy_table(0), 1);
        assert_eq!(copy_table(3), 4);
        assert_eq!(copy_table(4), 8);
        assert_eq!(copy_table(7), 16);
        assert_eq!(table_after(&[0; 9], 16), Some(32));
        assert_eq!(table_after(&[0; 10], 16), Some(64));
        assert_eq!(table_after(&[0; 11], 16), None);
        assert_eq!(table_after(&[0; 9], 64), None);
        assert_eq!(table_after(&(0..12).collect::<Vec<_>>(), 16), Some(16));
        assert_eq!(table_after(&(0..13).collect::<Vec<_>>(), 16), Some(32));
    }

    #[test]
    fn colliding_keys_grow_the_table_as_java_does() {
        // Printed by `new HashMap<>(linkedHashMap)` on Java 25: the
        // fourteen keys share a bucket until the table reaches 64.
        let mut copied = items("aa bb cc dd ee ff gg hh ii jj kk ll mm nn");
        order(&mut copied, Built::Copy).unwrap();
        assert_eq!(
            keys(&copied),
            [
                "bb", "dd", "ff", "hh", "jj", "ll", "nn", "aa", "cc", "ee", "gg", "ii", "kk", "mm"
            ]
        );
    }

    #[test]
    fn order_is_by_bucket_then_insertion() {
        // "a" = 97 -> bucket 1 of 16; "b" = 98 -> 2; "q" = 113 -> 1.
        let mut puts = items("b q a");
        order(&mut puts, Built::Puts).unwrap();
        assert_eq!(keys(&puts), ["q", "a", "b"]);
    }
}
