//! The balancer's sorts: nodes by weight (`NodeSorter`) and indices by
//! how unbalanced they are. Both are Lucene `IntroSorter`s, which are not
//! stable, so equal weights keep the order the swaps leave them in; the
//! port in `lucene-util` swaps as Lucene does.

use std::cmp::Ordering;

use lucene_util::sorter::{IntroTarget, intro_sort};

/// `Float.compare`: by value, with `-0.0` below `0.0` and `NaN` above
/// everything and equal to itself.
pub(crate) fn float_compare(a: f32, b: f32) -> i32 {
    if a < b {
        return -1;
    }
    if a > b {
        return 1;
    }
    let bits = |v: f32| -> i32 {
        if v.is_nan() {
            0x7fc0_0000
        } else {
            v.to_bits().cast_signed()
        }
    };
    match bits(a).cmp(&bits(b)) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// `NodeSorter`'s arrays: model node numbers and their weights, sorted
/// lightest first.
pub(crate) struct ByWeight<'s> {
    pub nodes: &'s mut [usize],
    pub weights: &'s mut [f32],
    pivot: f32,
}

impl<'s> ByWeight<'s> {
    pub(crate) fn new(nodes: &'s mut [usize], weights: &'s mut [f32]) -> Self {
        Self {
            nodes,
            weights,
            pivot: 0.0,
        }
    }

    /// `sort(from, to)`.
    pub(crate) fn sort(&mut self, from: usize, to: usize) {
        intro_sort(self, from, to);
    }
}

impl IntroTarget for ByWeight<'_> {
    fn swap(&mut self, i: usize, j: usize) {
        self.nodes.swap(i, j);
        self.weights.swap(i, j);
    }

    fn set_pivot(&mut self, i: usize) {
        self.pivot = self.weights[i];
    }

    fn compare_pivot(&mut self, j: usize) -> i32 {
        float_compare(self.pivot, self.weights[j])
    }

    fn compare(&mut self, i: usize, j: usize) -> i32 {
        float_compare(self.weights[i], self.weights[j])
    }
}

/// `buildWeightOrderedIndices`' sorter: index names by their nodes'
/// weight spread, widest first.
struct BySpread<'s> {
    names: &'s mut [String],
    deltas: &'s mut [f32],
    pivot: f32,
}

impl IntroTarget for BySpread<'_> {
    fn swap(&mut self, i: usize, j: usize) {
        self.names.swap(i, j);
        self.deltas.swap(i, j);
    }

    fn set_pivot(&mut self, i: usize) {
        self.pivot = self.deltas[i];
    }

    fn compare_pivot(&mut self, j: usize) -> i32 {
        float_compare(self.deltas[j], self.pivot)
    }

    fn compare(&mut self, i: usize, j: usize) -> i32 {
        float_compare(self.deltas[j], self.deltas[i])
    }
}

/// Sorts `names` by `deltas`, widest first.
pub(crate) fn by_spread(names: &mut [String], deltas: &mut [f32]) {
    let len = names.len().min(deltas.len());
    let mut target = BySpread {
        names,
        deltas,
        pivot: 0.0,
    };
    intro_sort(&mut target, 0, len);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_compare_is_javas() {
        assert_eq!(float_compare(1.0, 2.0), -1);
        assert_eq!(float_compare(2.0, 1.0), 1);
        assert_eq!(float_compare(1.0, 1.0), 0);
        assert_eq!(float_compare(-0.0, 0.0), -1);
        assert_eq!(float_compare(0.0, -0.0), 1);
        assert_eq!(float_compare(f32::NAN, f32::INFINITY), 1);
        assert_eq!(float_compare(f32::NAN, f32::NAN), 0);
        assert_eq!(float_compare(f32::INFINITY, f32::NAN), -1);
    }

    #[test]
    fn nodes_sort_lightest_first_and_indices_widest_first() {
        let mut nodes = vec![0, 1, 2, 3];
        let mut weights = vec![3.0, -1.0, 2.0, 0.5];
        ByWeight::new(&mut nodes, &mut weights).sort(0, 4);
        assert_eq!(nodes, [1, 3, 2, 0]);
        assert_eq!(weights, [-1.0, 0.5, 2.0, 3.0]);
        let mut names: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
        let mut deltas = vec![1.0, 3.0, 2.0];
        by_spread(&mut names, &mut deltas);
        assert_eq!(names, ["b", "c", "a"]);
    }

    #[test]
    fn many_nodes_sort_past_the_insertion_threshold() {
        let mut nodes: Vec<usize> = (0..50).collect();
        let mut weights: Vec<f32> = (0..50u16).map(|i| f32::from((i * 37) % 50)).collect();
        ByWeight::new(&mut nodes, &mut weights).sort(0, 50);
        assert!(weights.windows(2).all(|w| w[0] <= w[1]));
        let mut seen = nodes.clone();
        seen.sort_unstable();
        assert_eq!(seen, (0..50).collect::<Vec<_>>());
    }

    #[test]
    fn many_indices_sort_widest_first_and_keep_their_names() {
        let mut names: Vec<String> = (0..40).map(|i| format!("i{i}")).collect();
        let mut deltas: Vec<f32> = (0..40u16).map(|i| f32::from((i * 7) % 40)).collect();
        by_spread(&mut names, &mut deltas);
        assert!(deltas.windows(2).all(|w| w[0] >= w[1]));
        for (name, delta) in names.iter().zip(&deltas) {
            let i: u16 = name[1..].parse().unwrap();
            assert_eq!(f32::from((i * 7) % 40), *delta, "{name}");
        }
    }
}
