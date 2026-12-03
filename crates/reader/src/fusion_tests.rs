//! The fusion's recorded and edge cases. Compiled only under `#[cfg(test)]`.

use super::*;

/// The one-shard example recorded from stock 3.10.0: `match apple` over docs
/// 2 and 1, `knn` over docs 1, 3 and 2.
fn one_shard() -> Vec<ShardLists> {
    // Hit numbers: 0 = doc 1, 1 = doc 2, 2 = doc 3.
    vec![ShardLists {
        hits: 3,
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
            lists: vec![vec![(0, 4.0), (1, 2.0)]],
        },
        ShardLists {
            hits: 1,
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
        lists: vec![vec![(0, 7.5)]],
    }];
    let got = Fusion::default().fuse(&shards, 1).expect("fuses");
    assert!(close(got[0][0], 1.0));
}

#[test]
fn a_sub_query_with_no_hits_adds_nothing_but_its_weight() {
    let shards = vec![ShardLists {
        hits: 1,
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
        lists: vec![vec![]; 3],
    }];
    assert_eq!(
        f.fuse(&shards, 3).expect_err("refused"),
        "number of weights [2] must match number of sub-queries [3] in hybrid query"
    );
    assert_eq!(f.check(2), Ok(()));
}
