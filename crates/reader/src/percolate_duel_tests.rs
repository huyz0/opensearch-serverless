//! AC-3's duel, as Java's `CandidateQueryTests.testDuel`: seeded random
//! stored queries and documents, each stored query's fields written from
//! its analysis; every stored query that matches is a candidate. Compiled
//! only under `#[cfg(test)]`.

// ARITH: test arithmetic over small fixed counts.
#![allow(clippy::arithmetic_side_effects)]

use lucene_analysis::Analyzer;

use super::{DOCS, STORED, Stored, candidates_of, split_over, stored_source, verified};
use crate::lucene_query::{QueryContext, to_lucene};

const WORDS: &[&str] = &["red", "blue", "green", "fox", "dog", "cat", "big", "old"];

struct Rng(u64);

impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % u64::try_from(n).expect("small")).expect("small")
    }

    fn word(&mut self) -> &'static str {
        WORDS[self.next(WORDS.len())]
    }
}

fn leaf(r: &mut Rng) -> String {
    match r.next(9) {
        0 => format!(r#"{{"term":{{"k":"{}"}}}}"#, r.word()),
        1 => format!(r#"{{"terms":{{"k":["{}","{}"]}}}}"#, r.word(), r.word()),
        2 => format!(r#"{{"match":{{"t":"{} {}"}}}}"#, r.word(), r.word()),
        3 => format!(
            r#"{{"match":{{"t":{{"query":"{} {}","operator":"and"}}}}}}"#,
            r.word(),
            r.word()
        ),
        4 => format!(r#"{{"match_phrase":{{"t":"{} {}"}}}}"#, r.word(), r.word()),
        5 => format!(r#"{{"range":{{"n":{{"gte":{}}}}}}}"#, r.next(10)),
        6 => r#"{"match_all":{}}"#.to_owned(),
        7 => format!(
            r#"{{"nested":{{"path":"o","query":{{"term":{{"o.w":"{}"}}}}}}}}"#,
            r.word()
        ),
        _ => format!(r#"{{"span_term":{{"t":"{}"}}}}"#, r.word()),
    }
}

fn query(r: &mut Rng, depth: u32) -> String {
    if depth == 0 || r.next(3) == 0 {
        return leaf(r);
    }
    let clauses = |r: &mut Rng| {
        (0..1 + r.next(3))
            .map(|_| query(r, depth - 1))
            .collect::<Vec<_>>()
            .join(",")
    };
    match r.next(4) {
        0 => format!(r#"{{"dis_max":{{"queries":[{}]}}}}"#, clauses(r)),
        1 => format!(
            r#"{{"constant_score":{{"filter":{}}}}}"#,
            query(r, depth - 1)
        ),
        _ => {
            let mut parts = Vec::new();
            for occur in ["must", "filter", "should", "must_not"] {
                if r.next(2) == 0 {
                    parts.push(format!(r#""{occur}":[{}]"#, clauses(r)));
                }
            }
            if r.next(3) == 0 {
                parts.push(format!(r#""minimum_should_match":{}"#, r.next(3)));
            }
            format!(r#"{{"bool":{{{}}}}}"#, parts.join(","))
        }
    }
}

fn document(r: &mut Rng) -> String {
    let words: Vec<&str> = (0..r.next(5)).map(|_| r.word()).collect();
    format!(
        r#"{{"t":"{}","k":"{}","n":{},"o":[{{"w":"{}"}}]}}"#,
        words.join(" "),
        r.word(),
        r.next(10),
        r.word()
    )
}

/// The fields part C writes for a stored query, from its analysis.
fn written(query: &str) -> String {
    let mapping = crate::mapping::Mapping::from_json(DOCS).expect("mapping");
    let analyzer = Analyzer::standard(None);
    let volatile = std::sync::atomic::AtomicBool::new(false);
    let cx = QueryContext {
        mapping: &mapping,
        analyzer: &analyzer,
        max_doc: 5,
        knn: None,
        pinned: None,
        custom: None,
        now_millis: Some(1_700_000_000_000),
        shard: None,
        volatile: Some(&volatile),
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    let parsed = crate::percolate::parse_stored(query).expect("parses");
    let built = to_lucene(&parsed, &cx).expect("builds");
    let a = crate::percolate_analyze::analyze_built(
        &built,
        volatile.load(std::sync::atomic::Ordering::Relaxed),
    );
    let results: Vec<&str> = if a.unknown {
        vec!["failed"]
    } else if a.match_all {
        if a.verified {
            vec!["failed", "complete"]
        } else {
            vec!["failed"]
        }
    } else if a.verified {
        vec!["complete"]
    } else {
        vec!["partial"]
    };
    let terms = if a.unknown {
        vec![]
    } else {
        a.terms
            .iter()
            .map(|(f, v)| (f.clone(), String::from_utf8(v.clone()).expect("utf-8")))
            .collect()
    };
    let msm = (!a.unknown).then(|| i64::try_from(a.msm).expect("small"));
    stored_source(&Stored {
        results: &results,
        terms,
        msm,
    })
}

#[test]
fn every_stored_query_that_matches_is_a_candidate() {
    let mut r = Rng(0x2545_f491_4f6c_dd1d);
    let queries: Vec<String> = (0..300).map(|_| query(&mut r, 3)).collect();
    let stored: Vec<String> = queries.iter().map(|q| written(q)).collect();
    let mut narrowed = 0usize;
    for _ in 0..40 {
        let docs: Vec<String> = (0..1 + r.next(2)).map(|_| document(&mut r)).collect();
        let found = candidates_of(STORED, &stored, &docs);
        let matches = verified(&queries, &docs);
        for m in &matches {
            assert!(
                found.binary_search(m).is_ok(),
                "{} matches {docs:?} and is no candidate: {}",
                queries[usize::try_from(*m).expect("small")],
                stored[usize::try_from(*m).expect("small")]
            );
        }
        narrowed = narrowed.saturating_add(queries.len().saturating_sub(found.len()));
    }
    assert!(
        narrowed > 1_000,
        "only {narrowed} stored queries narrowed away"
    );
}

/// docs/specs/query-percolate-shortcut AC-1: a candidate the shortcut
/// takes unverified, for one document without nested ones, does match it.
#[test]
fn every_candidate_taken_unverified_matches() {
    let mut r = Rng(0x9e37_79b9_7f4a_7c15);
    let queries: Vec<String> = (0..300).map(|_| query(&mut r, 3)).collect();
    let stored: Vec<String> = queries.iter().map(|q| written(q)).collect();
    let mut taken = 0usize;
    for _ in 0..40 {
        let words: Vec<&str> = (0..r.next(5)).map(|_| r.word()).collect();
        let doc = format!(
            r#"{{"t":"{}","k":"{}","n":{}}}"#,
            words.join(" "),
            r.word(),
            r.next(10)
        );
        let docs = [doc];
        let matches = verified(&queries, &docs);
        let parts: [super::Part<'_>; 1] = [(STORED, &stored, &[])];
        let split = split_over(&parts, &docs, true).remove(0);
        for m in split.verified() {
            assert!(
                matches.contains(m),
                "{} is taken unverified for {docs:?} and does not match: {}",
                queries[usize::try_from(*m).expect("small")],
                stored[usize::try_from(*m).expect("small")]
            );
        }
        for m in &matches {
            assert!(
                split.docs.contains(m),
                "{} matches {docs:?} and is no candidate",
                queries[usize::try_from(*m).expect("small")]
            );
        }
        taken = taken.saturating_add(split.verified);
    }
    assert!(taken > 100, "only {taken} candidates taken unverified");
}
