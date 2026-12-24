//! `CountedBitSet`: a fixed bit set that counts its set bits and frees its
//! words once every bit is set.

/// Bits in one set: `LocalCheckpointTracker.BIT_SET_SIZE`.
pub(crate) const BIT_SET_SIZE: usize = 1024;

const WORDS: usize = BIT_SET_SIZE / 64;

/// 1,024 bits; all of them set once the words are released.
#[derive(Debug, Clone)]
pub(crate) struct CountedBitSet {
    on_bits: usize,
    words: Option<Box<[u64; WORDS]>>,
}

impl CountedBitSet {
    pub(crate) fn new() -> Self {
        Self {
            on_bits: 0,
            // ALLOC: 128 bytes, one per 1,024 sequence numbers in flight.
            words: Some(Box::new([0; WORDS])),
        }
    }

    /// Whether bit `index` (below [`BIT_SET_SIZE`]) is set.
    pub(crate) fn get(&self, index: usize) -> bool {
        self.words.as_ref().is_none_or(|w| {
            w.get(index / 64)
                .is_some_and(|word| word & (1u64 << (index % 64)) != 0)
        })
    }

    /// Sets bit `index`; the words go once all are set.
    pub(crate) fn set(&mut self, index: usize) {
        let Some(words) = self.words.as_mut() else {
            return;
        };
        let Some(word) = words.get_mut(index / 64) else {
            return;
        };
        let bit = 1u64 << (index % 64);
        if *word & bit == 0 {
            *word |= bit;
            self.on_bits = self.on_bits.saturating_add(1);
            if self.on_bits == BIT_SET_SIZE {
                self.words = None;
            }
        }
    }

    /// Bits set.
    #[cfg(test)]
    pub(crate) fn cardinality(&self) -> usize {
        self.on_bits
    }

    /// Whether the words were released.
    #[cfg(test)]
    pub(crate) fn is_released(&self) -> bool {
        self.words.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // CountedBitSetTests.testCompareToFixedBitset / testReleaseInternalBitSet
    #[test]
    fn counts_set_bits_once_and_releases_when_full() {
        let mut set = CountedBitSet::new();
        for i in (0..BIT_SET_SIZE).rev() {
            assert!(!set.get(i));
            set.set(i);
            set.set(i);
            assert!(set.get(i));
            assert_eq!(set.cardinality(), BIT_SET_SIZE - i);
            assert_eq!(set.is_released(), i == 0);
            if i > 0 {
                assert!(!set.get(i - 1));
            }
        }
        set.set(5);
        assert!(set.get(BIT_SET_SIZE - 1) && set.get(0));
        assert_eq!(set.cardinality(), BIT_SET_SIZE);
    }

    #[test]
    fn an_index_past_the_set_is_neither_set_nor_got() {
        let mut set = CountedBitSet::new();
        set.set(BIT_SET_SIZE);
        assert!(!set.get(BIT_SET_SIZE));
        assert_eq!(set.cardinality(), 0);
    }
}
