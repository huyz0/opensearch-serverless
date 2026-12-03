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
        parts: Some(Parts { lists }),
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
