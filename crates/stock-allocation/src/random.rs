//! The draws a round shuffles with (`Randomness.shuffle`).
//!
//! Java shuffles the unassigned copies at the start of each round, so a
//! copy that keeps failing does not keep going first, and the nodes the
//! balancer walks when it moves copies off nodes they cannot stay on.
//! Here the host supplies the draws: [`Lcg`] is a small seeded generator
//! for hosts and tests alike.

/// A source of bounded draws, as `java.util.Random.nextInt(bound)`.
pub trait Randomness {
    /// A value in `0..bound`; `bound` is above zero.
    fn next_int(&mut self, bound: i32) -> i32;
}

/// A 64-bit linear congruential generator whose top 31 bits make each
/// draw. The recorder's stand-in for Java's test randomness draws the
/// same way, so a recorded round shuffles as it did in Java.
#[derive(Debug, Clone)]
pub struct Lcg {
    state: u64,
}

impl Lcg {
    /// A generator started at `seed`.
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }
}

impl Randomness for Lcg {
    fn next_int(&mut self, bound: i32) -> i32 {
        self.state = self
            .state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let top = i32::try_from(self.state >> 33).unwrap_or(i32::MAX);
        if bound <= 0 {
            return 0;
        }
        top.checked_rem(bound).unwrap_or(0)
    }
}

/// `Collections.shuffle(list, random)`: from the last place down, each
/// place swaps with one drawn at or before it.
pub(crate) fn shuffle<T>(items: &mut [T], random: &mut dyn Randomness) {
    let mut i = items.len();
    while i > 1 {
        let bound = i32::try_from(i).unwrap_or(i32::MAX);
        let drawn = usize::try_from(random.next_int(bound)).unwrap_or(0);
        let last = i.saturating_sub(1);
        items.swap(last, drawn.min(last));
        i = last;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Zero;

    impl Randomness for Zero {
        fn next_int(&mut self, _bound: i32) -> i32 {
            0
        }
    }

    #[test]
    fn draws_stay_in_bounds_and_repeat_from_a_seed() {
        let mut a = Lcg::new(7);
        let mut b = Lcg::new(7);
        let drawn: Vec<i32> = (1..50).map(|n| a.next_int(n)).collect();
        assert!(drawn.iter().zip(1..).all(|(d, n)| (0..n).contains(d)));
        assert_eq!(drawn, (1..50).map(|n| b.next_int(n)).collect::<Vec<_>>());
        assert_eq!(Lcg::new(7).next_int(0), 0);
        // The first draw from seed 1, worked out by hand.
        let first = 1u64
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        assert_eq!(
            Lcg::new(1).next_int(1000),
            i32::try_from(first >> 33).unwrap() % 1000
        );
    }

    #[test]
    fn shuffle_swaps_as_collections_shuffle() {
        // All-zero draws: each place from the end swaps with the first.
        let mut v = [1, 2, 3, 4];
        shuffle(&mut v, &mut Zero);
        assert_eq!(v, [2, 3, 4, 1]);
        let mut one = [9];
        shuffle(&mut one, &mut Zero);
        assert_eq!(one, [9]);
        // Java draws once per place but the first: the stream stays in step.
        let mut lcg = Lcg::new(3);
        shuffle(&mut v, &mut lcg);
        let mut twin = Lcg::new(3);
        for bound in [4, 3, 2] {
            twin.next_int(bound);
        }
        assert_eq!(lcg.next_int(1000), twin.next_int(1000));
    }
}
