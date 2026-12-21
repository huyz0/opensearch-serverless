//! Stock TermVectorsFilter using only statistics already computed for the reply.
use super::{FieldAnswer, RestError, Value};

const LIMIT: usize = 25;

#[derive(Clone)]
pub(super) struct Filter {
    limit: usize,
    term: std::ops::RangeInclusive<i64>,
    docs: std::ops::RangeInclusive<i64>,
}

impl Filter {
    pub(super) fn parse(value: &Value) -> Result<Self, RestError> {
        let bad = || {
            RestError::illegal_argument(
                "[filter] expects frequency limits and max_num_terms from 1 to 25",
            )
        };
        let mut limit = LIMIT;
        let (mut min, mut max, mut lo, mut hi) = (0, i64::from(i32::MAX), 0, i64::from(i32::MAX));
        for (key, value) in value.as_object().ok_or_else(bad)? {
            let n = value
                .as_i64()
                .filter(|v| i32::try_from(*v).is_ok())
                .ok_or_else(bad)?;
            match key.as_str() {
                "min_term_freq" => min = n,
                "max_term_freq" => max = n,
                "min_doc_freq" => lo = n,
                "max_doc_freq" => hi = n,
                "max_num_terms" => {
                    limit = usize::try_from(n)
                        .ok()
                        .filter(|v| (1..=LIMIT).contains(v))
                        .ok_or_else(bad)?
                }
                _ => return Err(bad()),
            }
        }
        Ok(Self {
            limit,
            term: min..=max,
            docs: lo..=hi,
        })
    }

    pub(super) fn select(&self, field: &FieldAnswer) -> Selected {
        let mut selected = Selected {
            heap: [(0, 0.0); LIMIT],
            len: 0,
        };
        let Some(stats) = &field.field else {
            return selected;
        };
        for (i, (term, entry)) in field.vector.terms.iter().zip(&field.terms).enumerate() {
            let Some(doc) = entry else {
                continue;
            };
            if doc.doc_freq == 0
                || !self.term.contains(&i64::from(term.freq))
                || !self.docs.contains(&doc.doc_freq)
            {
                continue;
            }
            // ClassicSimilarity.idf rounds to float before multiplying by frequency.
            let idf =
                (1.0 + ((stats.doc_count as f64 + 1.0) / (doc.doc_freq as f64 + 1.0)).ln()) as f32;
            selected.offer(self.limit, (i, term.freq as f32 * idf));
        }
        selected
    }
}

/// Lucene PriorityQueue keeps the earlier term on equal scores at capacity.
/// Store only indices so the response can stream in the original byte order.
pub(super) struct Selected {
    heap: [(usize, f32); LIMIT],
    len: usize,
}
impl Selected {
    pub(super) fn score(&self, index: usize) -> Option<f32> {
        self.heap[..self.len]
            .iter()
            .find(|(i, _)| *i == index)
            .map(|t| t.1)
    }
    // ARITH: the heap has at most LIMIT entries, with children below 2 * LIMIT + 1.
    #[allow(clippy::arithmetic_side_effects)]
    fn offer(&mut self, limit: usize, term: (usize, f32)) {
        if self.len < limit {
            let mut at = self.len;
            self.len += 1;
            while at > 0 {
                let parent = (at - 1) / 2;
                if self.heap[parent].1 <= term.1 {
                    break;
                }
                self.heap[at] = self.heap[parent];
                at = parent;
            }
            self.heap[at] = term;
        } else if self.heap[0].1 < term.1 {
            let mut at = 0;
            while 2 * at + 1 < self.len {
                let mut child = 2 * at + 1;
                if child + 1 < self.len && self.heap[child + 1].1 < self.heap[child].1 {
                    child += 1;
                }
                if self.heap[child].1 >= term.1 {
                    break;
                }
                self.heap[at] = self.heap[child];
                at = child;
            }
            self.heap[at] = term;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn core_options_ranking_matches_a_sorted_reference() {
        for limit in 1..=LIMIT {
            let mut q = Selected {
                heap: [(0, 0.0); LIMIT],
                len: 0,
            };
            let mut scores = Vec::new();
            for i in 0..81 {
                let score = ((i * 37) % 83) as f32;
                q.offer(limit, (i, score));
                scores.push((i, score));
                scores.sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
                scores.truncate(limit);
                for &(index, want) in &scores {
                    assert_eq!(q.score(index), Some(want));
                }
            }
        }
    }

    #[test]
    fn core_options_top_terms() {
        for n in [0, 26, -1] {
            assert!(Filter::parse(&json!({"max_num_terms":n})).is_err());
        }
        for invalid in [
            json!({"max_num_terms":1.2}),
            json!({"other":1}),
            json!({"max_term_freq":2147483648_i64}),
            json!(false),
        ] {
            assert!(Filter::parse(&invalid).is_err());
        }
        let filter = Filter::parse(&json!({"max_num_terms":25})).ok().unwrap();
        assert_eq!(filter.limit, 25);
        let mut q = Selected {
            heap: [(0, 0.0); LIMIT],
            len: 0,
        };
        for (i, score) in [4., 2., 3., 1., 2., 5., 6., 4.].into_iter().enumerate() {
            q.offer(3, (i, score));
        }
        assert_eq!(q.len, 3);
        assert_eq!(q.score(0), Some(4.));
        assert_eq!(q.score(5), Some(5.));
        assert_eq!(q.score(6), Some(6.));
        assert_eq!(q.score(7), None);

        // Lucene promotes the left child when both have equal scores.
        let mut tied = Selected {
            heap: [(0, 0.0); LIMIT],
            len: 0,
        };
        for (i, score) in [1., 2., 2., 3., 4.].into_iter().enumerate() {
            tied.offer(3, (i, score));
        }
        assert_eq!(tied.score(1), None);
        assert_eq!(tied.score(2), Some(2.));

        // A third term tied with the root stays in the right child. Later
        // evictions must retain the same equal-scoring winner as Lucene.
        let mut ranked = Selected {
            heap: [(0, 0.0); LIMIT],
            len: 0,
        };
        for (i, score) in [4., 3., 3., 4., 5., 5.].into_iter().enumerate() {
            ranked.offer(3, (i, score));
        }
        assert_eq!(ranked.score(0), None);
        assert_eq!(ranked.score(3), Some(4.));
        let mut q = Selected {
            heap: [(0, 0.0); LIMIT],
            len: 0,
        };
        for i in 0..=LIMIT {
            q.offer(filter.limit, (i, i as f32));
        }
        assert_eq!(q.len, LIMIT);
        assert_eq!(q.score(0), None);
        for i in 1..=LIMIT {
            assert_eq!(q.score(i), Some(i as f32));
        }
    }
}
