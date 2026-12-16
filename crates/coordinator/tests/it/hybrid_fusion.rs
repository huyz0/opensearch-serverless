//! docs/specs/hybrid-query: the coordinator fuses the sub-query scores of
//! every shard's hits, then merges by the fused score.

use oss_coordinator::search::{Params, SearchFailure, Shards, search};
use oss_reader::fetch::source_filter::SourceFilter;
use oss_reader::fusion::Fusion;
use oss_reader::hybrid::Parts;
use oss_reader::search::{Hit, Hits};

struct Fake(Vec<Option<Hits>>);

/// A shard of `docs` hits whose sub-query lists are `lists` (hit number, raw score).
fn shard(docs: &[i32], lists: Vec<Vec<(usize, f32)>>) -> Hits {
    Hits {
        total: docs.len() as u64,
        exact: true,
        max_score: None,
        hits: docs
            .iter()
            .map(|d| Hit {
                doc: *d,
                score: Some(0.0),
                sort: Default::default(),
            })
            .collect(),
        aggregations: Vec::new(),
        tracked: true,
        parts: Some(Parts { lists, keys: None }),
        total_as_int: false,
        typed_keys: false,
        metas: Vec::new(),
        pipelines: Vec::new(),
        source: SourceFilter::default(),
        fields: Vec::new(),
        explanations: Vec::new(),
        matched: Vec::new(),
        named_scores: false,
        highlight: None,
        meta: oss_reader::fetch::hit_meta::HitMeta::default(),
        inner: Vec::new(),
        terminated_early: None,
        suggest: Vec::new(),
        phrase: Vec::new(),
    }
}

impl Shards for Fake {
    type Query = Hits;
    type Error = String;

    fn index(&self, _shard: usize) -> &str {
        "idx"
    }

    fn query(&self, shard: usize) -> Result<Hits, String> {
        self.0[shard].clone().ok_or_else(|| "down".to_owned())
    }

    fn hits<'a>(&self, query: &'a Hits) -> &'a Hits {
        query
    }

    fn set_scores(&self, query: &mut Hits, scores: &[f32]) {
        for (hit, score) in query.hits.iter_mut().zip(scores) {
            hit.score = Some(*score);
        }
    }

    fn render(
        &self,
        shard: usize,
        query: &Hits,
        positions: &[usize],
    ) -> Result<Vec<Vec<u8>>, String> {
        Ok(positions
            .iter()
            .map(|p| {
                let h = &query.hits[*p];
                format!(
                    "{{\"h\":\"s{shard}d{}\",\"s\":{}}}",
                    h.doc,
                    h.score.unwrap_or(-1.0)
                )
                .into_bytes()
            })
            .collect())
    }

    fn render_top_hits(
        &self,
        _shard: usize,
        _query: &Hits,
        _result: &oss_reader::aggs::metric::top_hits::TopHitsResult,
        _positions: &[usize],
    ) -> Result<Vec<Vec<u8>>, String> {
        Err("none".into())
    }
}

fn params(fusion: Option<Fusion>, size: usize) -> Params {
    Params {
        fusion,
        from: 0,
        size,
        sorts: None,
        track_total_hits_up_to: Some(10_000),
        show_total: true,
        total_as_int: false,
        typed_keys: false,
        metas: Vec::new(),
        pipelines: Vec::new(),
        concurrency: 4,
        took_ms: 1,
        skipped: 0,
    }
}

fn body(f: &Fake, p: &Params) -> String {
    String::from_utf8(search(f, f.0.len(), p).expect("searches")).expect("utf8")
}

#[test]
fn the_extremes_span_the_shards_and_the_merge_takes_the_fused_order() {
    // One sub-query: shard 0 holds 4.0 and 2.0, shard 1 holds 1.0.
    let f = Fake(vec![
        Some(shard(&[7, 3], vec![vec![(0, 4.0), (1, 2.0)]])),
        Some(shard(&[5], vec![vec![(0, 1.0)]])),
    ]);
    let b = body(&f, &params(Some(Fusion::default()), 10));
    let at = |needle: &str| b.find(needle).unwrap_or_else(|| panic!("{needle} in {b}"));
    assert!(at("s0d7") < at("s0d3") && at("s0d3") < at("s1d5"), "{b}");
    assert!(b.contains(r#""s":0.001"#), "the minimum is 0.001: {b}");
}

#[test]
fn equal_fused_scores_order_by_document_within_a_shard_then_by_shard() {
    // Every hit has the same raw score, so every fused score is 1.0.
    let f = Fake(vec![
        Some(shard(&[9, 2], vec![vec![(0, 1.0), (1, 1.0)]])),
        Some(shard(&[4], vec![vec![(0, 1.0)]])),
    ]);
    let b = body(&f, &params(Some(Fusion::default()), 10));
    let at = |needle: &str| b.find(needle).expect(needle);
    assert!(at("s0d2") < at("s0d9") && at("s0d9") < at("s1d4"), "{b}");
}

#[test]
fn a_failed_shard_is_left_out_of_the_fusion_and_a_bad_weight_count_fails_the_search() {
    let f = Fake(vec![None, Some(shard(&[1], vec![vec![(0, 2.0)]]))]);
    let b = body(&f, &params(Some(Fusion::default()), 10));
    assert!(b.contains("s1d1") && b.contains(r#""failed":1"#), "{b}");
    let wrong = Fusion {
        weights: vec![0.5, 0.5],
        ..Fusion::default()
    };
    match search(&f, 2, &params(Some(wrong), 10)) {
        Err(SearchFailure::Fusion(m)) => assert!(m.contains("number of weights [2]"), "{m}"),
        other => panic!("expected a fusion failure, got {:?}", other.map(drop)),
    }
}

#[test]
fn a_shard_without_sub_query_lists_is_not_fused() {
    let mut plain = shard(&[1], vec![]);
    plain.parts = None;
    plain.hits[0].score = Some(3.0);
    let f = Fake(vec![Some(plain)]);
    let b = body(&f, &params(Some(Fusion::default()), 10));
    assert!(b.contains(r#""s":3"#), "{b}");
}

// docs/specs/hybrid-rrf AC-4
#[test]
fn reciprocal_rank_fusion_ranks_over_the_shards_and_the_merge_takes_its_order() {
    // Shard 0 holds documents 4 and 9, shard 1 document 4, each scored
    // alike by the one sub-query: the ranks run s0d4, s1d4, s0d9.
    let f = Fake(vec![
        Some(shard(&[4, 9], vec![vec![(0, 1.0), (1, 1.0)]])),
        Some(shard(&[4], vec![vec![(0, 1.0)]])),
    ]);
    let ranker = Fusion {
        rank_constant: Some(60),
        ..Fusion::default()
    };
    let b = body(&f, &params(Some(ranker), 10));
    let (first, second, third) = (
        b.find("s0d4").expect("first"),
        b.find("s1d4").expect("second"),
        b.find("s0d9").expect("third"),
    );
    assert!(first < second && second < third, "{b}");
}

fn min_score_body(min: f32) -> String {
    // One sub-query: shard 0 holds 4.0 and 2.0, shard 1 holds 1.0, so the
    // fused scores are 1.0, one third and 0.001.
    let f = Fake(vec![
        Some(shard(&[7, 3], vec![vec![(0, 4.0), (1, 2.0)]])),
        Some(shard(&[5], vec![vec![(0, 1.0)]])),
    ]);
    let fusion = Fusion {
        min_score: Some(min),
        ..Fusion::default()
    };
    body(&f, &params(Some(fusion), 10))
}

#[test]
fn a_min_score_cuts_the_fused_scores_and_the_total_counts_what_passes() {
    let b = min_score_body(0.3);
    assert!(
        b.contains("s0d7") && b.contains("s0d3") && !b.contains("s1d5"),
        "{b}"
    );
    assert!(b.contains(r#""total":{"value":2,"#), "{b}");
    // A score equal to the minimum passes; the best of nothing is 0.
    let exact = min_score_body(1.0);
    assert!(exact.contains("s0d7") && !exact.contains("s0d3"), "{exact}");
    assert!(exact.contains(r#""total":{"value":1,"#), "{exact}");
    let none = min_score_body(5.0);
    assert!(!none.contains("s0d7"), "{none}");
    assert!(
        none.contains(r#""total":{"value":0,"#) && none.contains(r#""max_score":0.0"#),
        "{none}"
    );
}

#[test]
fn a_min_score_total_is_held_to_the_tracked_bound_and_a_shard_with_no_hits_adds_nothing() {
    let run = |up_to: Option<i64>| {
        let f = Fake(vec![
            Some(shard(&[7, 3], vec![vec![(0, 4.0), (1, 2.0)]])),
            Some(shard(&[], vec![vec![]])),
            Some(shard(&[5], vec![vec![(0, 1.0)]])),
        ]);
        let fusion = Fusion {
            min_score: Some(0.3),
            ..Fusion::default()
        };
        let mut p = params(Some(fusion), 10);
        p.track_total_hits_up_to = up_to;
        body(&f, &p)
    };
    // Two hits pass; the empty shard and the cut one add none.
    let all = run(Some(10_000));
    assert!(
        all.contains(r#""total":{"value":2,"relation":"eq"}"#),
        "{all}"
    );
    let at = run(Some(2));
    assert!(
        at.contains(r#""total":{"value":2,"relation":"eq"}"#),
        "{at}"
    );
    let capped = run(Some(1));
    assert!(
        capped.contains(r#""total":{"value":1,"relation":"gte"}"#),
        "{capped}"
    );
    // A bound of zero or below counts every hit.
    let exact = run(Some(-1));
    assert!(exact.contains(r#""value":2,"relation":"eq""#), "{exact}");
}

#[test]
fn a_field_sorted_hybrid_search_skips_the_fusion_and_keeps_the_merge_order() {
    let make = || {
        let mut one = shard(&[1], vec![vec![(0, 4.0)]]);
        one.hits[0].score = Some(3.0);
        Fake(vec![Some(one)])
    };
    let sorted = Fusion {
        sorted: true,
        ..Fusion::default()
    };
    let b = body(&make(), &params(Some(sorted), 10));
    assert!(b.contains(r#""s":3"#), "{b}");
    let fused = body(&make(), &params(Some(Fusion::default()), 10));
    assert!(!fused.contains(r#""s":3"#), "{fused}");
}

#[test]
fn a_collapse_keeps_the_first_hit_of_each_group_in_the_fused_order_and_the_total_stays() {
    // Hits 0 and 2 share a group, hit 1 has another, hits 3 and 4 have none.
    let make = || {
        let mut one = shard(
            &[10, 11, 12, 13, 14],
            vec![vec![(0, 5.0), (1, 4.0), (2, 3.0), (3, 2.0), (4, 1.0)]],
        );
        one.parts.as_mut().expect("parts").keys = Some(vec![
            Some(b"a".to_vec()),
            Some(b"b".to_vec()),
            Some(b"a".to_vec()),
            None,
            None,
        ]);
        Fake(vec![Some(one)])
    };
    let b = body(&make(), &params(Some(Fusion::default()), 10));
    assert!(
        b.contains("s0d10") && b.contains("s0d11") && b.contains("s0d13"),
        "{b}"
    );
    assert!(!b.contains("s0d12") && !b.contains("s0d14"), "{b}");
    assert!(b.contains(r#""total":{"value":5,"#), "{b}");
}

#[test]
fn a_collapse_over_shards_keeps_the_best_fused_hit_of_a_group_whichever_shard_holds_it() {
    let keyed = |docs: &[i32], list: Vec<(usize, f32)>, keys: Vec<&[u8]>| {
        let mut one = shard(docs, vec![list]);
        one.parts.as_mut().expect("parts").keys =
            Some(keys.into_iter().map(|k| Some(k.to_vec())).collect());
        one
    };
    // Fused: s0d1 1.0, s1d2 0.5, s0d3 0.25; groups: s0d1 a, s0d3 b, s1d2 a.
    let f = Fake(vec![
        Some(keyed(&[1, 3], vec![(0, 4.0), (1, 1.0)], vec![b"a", b"b"])),
        Some(keyed(&[2], vec![(0, 2.0)], vec![b"a"])),
    ]);
    let b = body(&f, &params(Some(Fusion::default()), 10));
    assert!(b.contains("s0d1") && b.contains("s0d3"), "{b}");
    assert!(!b.contains("s1d2"), "{b}");
}
