//! The fusion's recorded and edge cases. Compiled only under `#[cfg(test)]`.

use super::*;

/// The one-shard example recorded from stock 3.10.0: `match apple` over docs
/// 2 and 1, `knn` over docs 1, 3 and 2.
fn one_shard() -> Vec<ShardLists> {
    // Hit numbers: 0 = doc 1, 1 = doc 2, 2 = doc 3.
    vec![ShardLists {
        hits: 3,
        docs: (0..3).collect(),
        lists: vec![
            vec![(1, 0.364_814_3), (0, 0.277_258_9)],
            vec![(0, 1.0), (2, 0.666_666_7), (1, 0.333_333_34)],
        ],
    }]
}

fn weighted(normalization: Normalization, combination: Combination, w: &[f32]) -> Fusion {
    Fusion {
        normalization,
        combination,
        weights: w.to_vec(),
        rank_constant: None,
        min_score: None,
        sorted: false,
    }
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-6
}

#[test]
fn min_max_with_arithmetic_weights_matches_the_recorded_scores() {
    let f = weighted(Normalization::MinMax, Combination::Arithmetic, &[0.3, 0.7]);
    let got = f.fuse(&one_shard(), 2).expect("fuses");
    let got = &got[0];
    // doc 1: match is its sub-query's minimum, so 0.001; knn is the maximum.
    assert!(close(got[0], 0.7003), "{got:?}");
    assert!(close(got[1], 0.3007), "{got:?}");
    // doc 3 has no match hit: that score is zero and still weighs.
    assert!(close(got[2], 0.35), "{got:?}");
}

#[test]
fn l2_divides_by_the_norm_over_every_shard() {
    let f = weighted(Normalization::L2, Combination::Arithmetic, &[0.3, 0.7]);
    let got = f.fuse(&one_shard(), 2).expect("fuses");
    assert!(close(got[0][0], 0.742_773_6), "{:?}", got[0]);
    assert!(close(got[0][1], 0.425_931_57), "{:?}", got[0]);
    assert!(close(got[0][2], 0.374_165_77), "{:?}", got[0]);
}

#[test]
fn geometric_and_harmonic_skip_the_zero_a_missing_hit_gives() {
    let geo = weighted(Normalization::MinMax, Combination::Geometric, &[0.4, 0.6]);
    let got = geo.fuse(&one_shard(), 2).expect("fuses");
    assert!(
        close(got[0][2], 0.5),
        "doc 3 takes its knn score alone: {:?}",
        got[0]
    );
    assert!(close(got[0][0], 0.063_095_74), "{:?}", got[0]);
    let har = weighted(Normalization::MinMax, Combination::Harmonic, &[0.4, 0.6]);
    let got = har.fuse(&one_shard(), 2).expect("fuses");
    assert!(close(got[0][2], 0.5), "{:?}", got[0]);
    assert!(close(got[0][0], 0.002_496_256), "{:?}", got[0]);
}

#[test]
fn no_weights_weigh_each_sub_query_one() {
    let got = Fusion::default().fuse(&one_shard(), 2).expect("fuses");
    assert!(close(got[0][0], 0.5005), "{:?}", got[0]);
    assert!(close(got[0][2], 0.25), "{:?}", got[0]);
}

#[test]
fn the_extremes_span_the_shards_not_one_of_them() {
    // Shard 0 holds the sub-query's 4.0 and 2.0, shard 1 its 1.0.
    let shards = vec![
        ShardLists {
            hits: 2,
            docs: (0..2).collect(),
            lists: vec![vec![(0, 4.0), (1, 2.0)]],
        },
        ShardLists {
            hits: 1,
            docs: (0..1).collect(),
            lists: vec![vec![(0, 1.0)]],
        },
    ];
    let got = Fusion::default().fuse(&shards, 1).expect("fuses");
    assert!(close(got[0][0], 1.0));
    assert!(close(got[0][1], 1.0 / 3.0));
    assert!(close(got[1][0], MIN_SCORE));
}

#[test]
fn a_lone_score_is_one() {
    let shards = vec![ShardLists {
        hits: 1,
        docs: (0..1).collect(),
        lists: vec![vec![(0, 7.5)]],
    }];
    let got = Fusion::default().fuse(&shards, 1).expect("fuses");
    assert!(close(got[0][0], 1.0));
}

#[test]
fn a_sub_query_with_no_hits_adds_nothing_but_its_weight() {
    let shards = vec![ShardLists {
        hits: 1,
        docs: (0..1).collect(),
        lists: vec![vec![(0, 2.0)], vec![]],
    }];
    let got = Fusion::default().fuse(&shards, 2).expect("fuses");
    // One score of 1.0 (a lone score) over two weights of 1.0.
    assert!(close(got[0][0], 0.5), "{got:?}");
}

#[test]
fn weights_must_match_the_sub_queries() {
    let f = weighted(Normalization::MinMax, Combination::Arithmetic, &[0.5, 0.5]);
    let shards = vec![ShardLists {
        hits: 0,
        docs: (0..0).collect(),
        lists: vec![vec![]; 3],
    }];
    assert_eq!(
        f.fuse(&shards, 3).expect_err("refused"),
        "number of weights [2] must match number of sub-queries [3] in hybrid query"
    );
    assert_eq!(f.check(2), Ok(()));
}

fn ranker(constant: i32, weights: &[f32]) -> Fusion {
    Fusion {
        rank_constant: Some(constant),
        weights: weights.to_vec(),
        ..Fusion::default()
    }
}

// docs/specs/hybrid-rrf AC-3
#[test]
fn a_rank_scores_one_over_the_constant_and_the_place_rounded_to_ten_decimals() {
    // The values stock 3.10.0 recorded for the default constant of 60.
    assert_eq!(score_for_rank(0, 60), 0.016_393_442);
    assert_eq!(score_for_rank(2, 60), 0.015_873_017);
    assert_eq!(score_for_rank(0, 10), 0.090_909_09);
    assert_eq!(score_for_rank(0, 10_000), 0.000_099_99);
    // 1 / 3 rounds at the tenth decimal, not at the float's.
    assert_eq!(score_for_rank(2, 0), (3_333_333_333.0_f64 / 1.0e10) as f32);
}

// docs/specs/hybrid-rrf AC-4
#[test]
fn a_hit_is_ranked_among_every_shard_s_hits_with_equal_scores_by_document_then_shard() {
    // Three shards each holding documents scored 1.0 by the one sub-query:
    // the recorded stock order is s0d0 s1d0 s2d0 s0d1 s1d1 s2d1 s1d2 s2d2.
    let shard = |docs: &[i32]| ShardLists {
        hits: docs.len(),
        docs: docs.to_vec(),
        lists: vec![(0..docs.len()).map(|h| (h, 1.0)).collect()],
    };
    let shards = vec![shard(&[0, 1]), shard(&[0, 1, 2]), shard(&[0, 1, 2])];
    let got = ranker(60, &[]).fuse(&shards, 1).expect("fuses");
    let by_rank = |rank: usize| score_for_rank(rank, 60);
    assert_eq!(got[0], vec![by_rank(0), by_rank(3)]);
    assert_eq!(got[1], vec![by_rank(1), by_rank(4), by_rank(6)]);
    assert_eq!(got[2], vec![by_rank(2), by_rank(5), by_rank(7)]);
}

// docs/specs/hybrid-rrf AC-5
#[test]
fn the_sub_queries_ranks_are_weighted_and_summed_and_a_missing_one_adds_nothing() {
    // Two sub-queries over one shard: hit 0 is first in both, hit 1 only in the second, as
    // the second's second place.
    let shards = vec![ShardLists {
        hits: 2,
        docs: vec![0, 1],
        lists: vec![vec![(0, 3.0)], vec![(0, 2.0), (1, 1.0)]],
    }];
    let plain = ranker(60, &[]).fuse(&shards, 2).expect("fuses");
    assert_eq!(plain[0][0], score_for_rank(0, 60) + score_for_rank(0, 60));
    assert_eq!(plain[0][1], score_for_rank(1, 60));
    let weighted = ranker(60, &[0.3, 0.7]).fuse(&shards, 2).expect("fuses");
    assert_eq!(
        weighted[0][0],
        score_for_rank(0, 60) * 0.3 + score_for_rank(0, 60) * 0.7
    );
    assert_eq!(weighted[0][1], score_for_rank(1, 60) * 0.7);
    assert!(ranker(60, &[0.5, 0.5]).fuse(&shards, 3).is_err());
}
