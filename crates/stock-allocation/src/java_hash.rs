//! The iteration order of a Java `HashSet<String>`, where an outcome
//! depends on it.
//!
//! Ported from `java.util.HashMap` (OpenJDK 21) as `HashSet` uses it: the
//! table grows by doubling once it holds more than three quarters of its
//! buckets, a key's bucket is its spread `String.hashCode` masked to the
//! table, and keys in one bucket keep their insertion order (a resize
//! splits a bucket without reordering it). Buckets turned into trees, past
//! eight keys in one bucket of a table of 64 or more, are not modelled: a
//! tree's root moves to the front of its bucket. The sets ordered here hold
//! a shard's copies, node ids, index names and constraint keys; a tree
//! bucket needs thousands of names.

/// `String.hashCode`: over the UTF-16 code units.
pub fn string_hash(s: &str) -> i32 {
    s.encode_utf16().fold(0i32, |h, unit| {
        h.wrapping_mul(31).wrapping_add(i32::from(unit))
    })
}

/// `HashMap.hash`: the high half folded into the low half.
fn spread(h: i32) -> u32 {
    let h = h as u32;
    h ^ (h >> 16)
}

/// `HashMap.tableSizeFor`: the power of two at or above `cap`.
fn table_size_for(cap: usize) -> usize {
    cap.max(1).next_power_of_two()
}

/// A `HashSet<String>` for its order alone.
#[derive(Debug, Clone)]
pub struct JavaHashSet {
    keys: Vec<String>,
    capacity: usize,
}

impl JavaHashSet {
    /// `new HashSet<>()`: sixteen buckets.
    pub fn new() -> Self {
        Self {
            keys: Vec::new(),
            capacity: 16,
        }
    }

    /// `new HashMap<>(m)` of a map holding `items` in this order: room
    /// for the keys at three quarters full plus one, rounded up to a
    /// power of two, then the keys added in order.
    pub fn copied<'a>(items: impl ExactSizeIterator<Item = &'a str>) -> Self {
        // `(int) ((float) size / 0.75f + 1.0f)`.
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        // ARITH: a map's size is far below f32's exact integer range.
        let wanted = (items.len() as f32 / 0.75 + 1.0) as usize;
        let mut set = Self {
            keys: Vec::new(),
            capacity: table_size_for(wanted),
        };
        for item in items {
            set.insert(item);
        }
        set
    }

    /// `new HashSet<>(c)` as JDK 19 and later size it (3.10.0 ships on
    /// a later JDK): room for at least twelve keys at three quarters full,
    /// rounded up to a power of two, then `c` added in its order.
    pub fn from_ordered<'a>(items: impl ExactSizeIterator<Item = &'a str>) -> Self {
        // HashMap.newHashMap(max(n, 12)): (int) Math.ceil(n / 0.75).
        let wanted = items.len().max(12).saturating_mul(4).div_ceil(3);
        let mut set = Self {
            keys: Vec::new(),
            capacity: table_size_for(wanted),
        };
        for item in items {
            set.insert(item);
        }
        set
    }

    /// `add`: a new key grows the table past three quarters full.
    pub fn insert(&mut self, key: &str) {
        if self.keys.iter().any(|k| k == key) {
            return;
        }
        // ALLOC: one key; these sets hold a shard's copies.
        self.keys.push(key.to_owned());
        let threshold = self.capacity.saturating_mul(3) / 4;
        if self.keys.len() > threshold {
            self.capacity = self.capacity.saturating_mul(2);
        }
    }

    /// `HashMap.computeIfAbsent`: unlike `put`, it grows a table already
    /// past three quarters full before it looks, present key or not, and
    /// does not grow it after adding.
    pub fn compute_if_absent(&mut self, key: &str) {
        if self.keys.len() > self.capacity.saturating_mul(3) / 4 {
            self.capacity = self.capacity.saturating_mul(2);
        }
        if !self.contains(key) {
            // ALLOC: one key; these sets hold a shard's copies or the nodes.
            self.keys.push(key.to_owned());
        }
    }

    /// `remove`: the table does not shrink.
    pub fn remove(&mut self, key: &str) {
        self.keys.retain(|k| k != key);
    }

    /// Whether `key` is present.
    pub fn contains(&self, key: &str) -> bool {
        self.keys.iter().any(|k| k == key)
    }

    /// How many keys.
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// The keys in the order Java iterates them.
    pub fn ordered(&self) -> Vec<&str> {
        let mask = u32::try_from(self.capacity.saturating_sub(1)).unwrap_or(u32::MAX);
        let mut keyed: Vec<(u32, usize, &str)> = self
            .keys
            .iter()
            .enumerate()
            .map(|(at, k)| (spread(string_hash(k)) & mask, at, k.as_str()))
            .collect();
        keyed.sort_unstable();
        keyed.into_iter().map(|(_, _, k)| k).collect()
    }
}

impl Default for JavaHashSet {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_hash_is_javas() {
        assert_eq!(string_hash(""), 0);
        assert_eq!(string_hash("a"), 97);
        assert_eq!(string_hash("hello"), 99_162_322);
        assert_eq!(string_hash("polygenelubricants"), i32::MIN);
        assert_eq!(string_hash("\u{1F600}"), 1772899);
    }

    #[test]
    fn a_copy_is_sized_from_its_source() {
        // (int) (3 / 0.75f + 1.0f) = 5, so eight buckets, not four.
        assert_eq!(JavaHashSet::copied(["a", "b", "c"].into_iter()).capacity, 8);
        assert_eq!(JavaHashSet::copied(std::iter::empty()).capacity, 1);
    }

    #[test]
    fn order_follows_buckets_then_insertion() {
        // "Aa" and "BB" share a hash, so a bucket: insertion order holds.
        let mut set = JavaHashSet::new();
        for k in ["BB", "b", "Aa", "a"] {
            set.insert(k);
        }
        assert_eq!(set.ordered(), vec!["BB", "Aa", "a", "b"]);
        set.remove("BB");
        set.insert("BB");
        assert_eq!(set.ordered(), vec!["Aa", "BB", "a", "b"]);
        assert!(set.contains("a") && !set.contains("c") && set.len() == 4 && !set.is_empty());
        set.insert("a");
        assert_eq!(set.len(), 4);
    }

    #[test]
    fn compute_if_absent_grows_before_not_after() {
        // As Java's HashMap: twelve puts, then the thirteenth key through
        // computeIfAbsent leaves sixteen buckets; the next call grows them.
        let mut set = JavaHashSet::new();
        for k in [
            "sb", "sc", "sd", "se", "sf", "sg", "sh", "si", "sj", "sk", "sl", "sm",
        ] {
            set.insert(k);
        }
        set.compute_if_absent("sa");
        assert_eq!(set.capacity, 16);
        assert_eq!(set.ordered()[11..], ["sa", "sb"]);
        set.remove("sa");
        assert_eq!(set.ordered().last(), Some(&"sb"));
        set.compute_if_absent("sa");
        set.compute_if_absent("sc");
        assert_eq!(set.capacity, 32);
        assert_eq!(set.ordered()[..2], ["sa", "sb"]);
        assert_eq!(set.len(), 13);
    }

    #[test]
    fn the_table_grows_past_three_quarters() {
        // 16 and 32 differ in bucket for a hash with bit 4 set: "p" is 112.
        let mut set = JavaHashSet::new();
        set.insert("p");
        set.insert("a");
        assert_eq!(set.ordered(), vec!["p", "a"]);
        for k in ["c", "d", "e", "f", "g", "h", "i", "j", "k", "l"] {
            set.insert(k);
        }
        assert_eq!(set.ordered().first(), Some(&"p"));
        set.insert("m");
        assert_eq!(set.ordered().first(), Some(&"a"));
        assert_eq!(set.capacity, 32);
        assert_eq!(set.ordered().last(), Some(&"p"));
        let copied = JavaHashSet::from_ordered(["x"; 0].into_iter());
        assert_eq!(copied.capacity, 16);
        let twelve: Vec<String> = (0..12).map(|i| i.to_string()).collect();
        let copied = JavaHashSet::from_ordered(twelve.iter().map(String::as_str));
        assert_eq!(copied.capacity, 16);
        let many: Vec<String> = (0..13).map(|i| i.to_string()).collect();
        let copied = JavaHashSet::from_ordered(many.iter().map(String::as_str));
        assert_eq!(copied.capacity, 32);
        assert!(JavaHashSet::default().is_empty());
    }
}
