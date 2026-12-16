//! Text-ranker tests: RankLib text model files and their scores.

// ARITH: test sizes are small constants; an overflow panics the test, which fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use super::tests::{close, parse};

// The text rankers: model files laid out as RankLib's `model()` writes them,
// scores recorded from RankyMcRankFace 0.4.0 (fixtures/ltr/ranklib-score.java,
// models from fixtures/ltr/gen_ranklib_text.py).
fn check_fixture(slug: &str, model: &str, scores: &str) {
    let m = parse("model/ranklib", model, 4).expect("parses");
    let mut rows = 0;
    for line in scores.lines() {
        let (vector, want) = line.split_once(" -> ").expect("a row");
        // ALLOC: test data.
        let vector: Vec<f32> = vector
            .split(' ')
            // ALLOC: test data.
            .map(|v| v.parse().expect("number"))
            .collect();
        let want: f32 = want.parse().expect("score");
        let got = m.score(&vector);
        assert!(
            close(got, want),
            "{slug}: {vector:?} scored {got}, expected {want}"
        );
        rows += 1;
    }
    assert_eq!(rows, 8);
}

macro_rules! fixture {
    ($slug:literal) => {
        check_fixture(
            $slug,
            include_str!(concat!(
                "../../../../fixtures/ltr/ranklib-",
                $slug,
                "-model.txt"
            )),
            include_str!(concat!(
                "../../../../fixtures/ltr/ranklib-",
                $slug,
                "-scores.txt"
            )),
        )
    };
}

#[test]
fn coordinate_ascent_scores_the_weighted_sum() {
    fixture!("coordinate-ascent");
}

#[test]
fn adarank_sums_its_repeated_weak_rankers() {
    fixture!("adarank");
}

#[test]
fn linear_regression_reads_the_constant_ranklib_loads() {
    fixture!("linear-regression");
}

#[test]
fn rankboost_counts_the_thresholds_a_feature_passes() {
    fixture!("rankboost");
}

#[test]
fn ranknet_feeds_logistic_units_through_two_hidden_layers() {
    fixture!("ranknet");
}

#[test]
fn lambdarank_feeds_logistic_units_through_a_hidden_layer() {
    fixture!("lambdarank");
}

#[test]
fn listnet_is_one_logistic_unit() {
    fixture!("listnet");
}

#[test]
fn a_text_ranker_naming_a_feature_the_set_lacks_or_missing_weights_is_refused() {
    assert!(parse("model/ranklib", "## AdaRank\n5:0.5\n", 4).is_err());
    assert!(parse("model/ranklib", "## AdaRank\n0:0.5\n", 4).is_err());
    assert!(parse("model/ranklib", "## RankBoost\n1:0.5\n", 4).is_err());
    assert!(parse("model/ranklib", "## Linear Regression\n1:0.5\n", 4).is_err());
    assert!(parse("model/ranklib", "## ListNet\n1 2\n0\n0 0 0.1\n", 4).is_err());
    assert!(
        parse(
            "model/ranklib",
            "## ListNet\n1 2\n0\n0 0 0.1\n0 1 0.1\n0 2 0.1\n",
            4
        )
        .is_ok()
    );
    assert!(parse("model/ranklib", "## ListNet\n1 2\n2\n3\n", 4).is_err());
    assert!(parse("model/ranklib", "## Mystery\n1:0.5\n", 4).is_err());
}
