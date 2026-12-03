//! `QueryAnalyzer.Result` and the way it combines results:
//! `handleConjunction` and `handleDisjunction` (modules/percolator,
//! OpenSearch 3.10.0). Where Java throws, the port gives an unknown result.

use std::collections::BTreeSet;

/// One extracted term: its field and its bytes (`QueryExtraction` of a
/// `Term`).
pub type Extraction = (String, Vec<u8>);

/// What a stored query is narrowed by: a percolated document is a candidate
/// when `match_all` is set, or when it holds `msm` of `terms`. A `verified`
/// candidate matches without being run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Analysis {
    /// The extracted terms.
    pub terms: BTreeSet<Extraction>,
    /// Whether a candidate is a match without verification.
    pub verified: bool,
    /// How many of `terms` a candidate holds at least.
    pub msm: usize,
    /// Whether every document is a candidate.
    pub match_all: bool,
    /// `Result.UNKNOWN`: nothing narrows the query.
    pub unknown: bool,
}

impl Analysis {
    /// `Result.UNKNOWN`.
    #[must_use]
    pub fn unknown() -> Self {
        Self::of(false, false, BTreeSet::new(), 0, true)
    }

    /// `Result.MATCH_NONE`.
    pub(super) fn match_none() -> Self {
        Self::of(false, true, BTreeSet::new(), 0, false)
    }

    /// `new Result(matchAllDocs, verified)`.
    pub(super) fn all(match_all: bool, verified: bool) -> Self {
        Self::of(match_all, verified, BTreeSet::new(), 0, false)
    }

    /// `new Result(verified, extractions, minimumShouldMatch)`, which Java
    /// refuses when the minimum exceeds the extractions.
    pub(super) fn terms(verified: bool, terms: BTreeSet<Extraction>, msm: usize) -> Self {
        if msm > terms.len() {
            return Self::unknown();
        }
        Self::of(false, verified, terms, msm, false)
    }

    fn of(
        match_all: bool,
        verified: bool,
        terms: BTreeSet<Extraction>,
        msm: usize,
        unknown: bool,
    ) -> Self {
        Self {
            terms,
            verified,
            msm,
            match_all,
            unknown,
        }
    }

    /// `unverify()`.
    pub(super) fn unverify(mut self) -> Self {
        self.verified = false;
        self
    }

    /// `isMatchNoDocs()`.
    fn match_no_docs(&self) -> bool {
        !self.unknown && !self.match_all && self.terms.is_empty()
    }
}

/// `handleConjunction`, over the results of a conjunction's clauses.
pub(super) fn conjunction(results: Vec<Analysis>) -> Analysis {
    let total = results.len();
    // ALLOC: one reference a clause, bounded by the stored query.
    let known: Vec<&Analysis> = results.iter().filter(|r| !r.unknown).collect();
    if known.is_empty() || total == 1 {
        // Every clause unknown, or one clause: the first.
        return results.into_iter().next().unwrap_or_else(Analysis::unknown);
    }
    if let Some(none) = known.iter().find(|r| r.match_no_docs()) {
        return (*none).clone();
    }
    let mut msm = 0usize;
    let mut verified = total == known.len();
    let mut match_all = true;
    // ALLOC: the union of the clauses' terms, bounded by the stored query.
    let mut terms = BTreeSet::new();
    for result in &known {
        let mut own = result.msm;
        for term in &result.terms {
            // A term seen in an earlier clause lowers the minimum, so a
            // document holding it once still counts it.
            if terms.contains(term) {
                own = own.saturating_sub(1);
                verified = false;
            }
        }
        msm = msm.saturating_add(own);
        if !result.verified || result.msm < result.terms.len() {
            verified = false;
        }
        match_all &= result.match_all;
        terms.extend(result.terms.iter().cloned());
    }
    if match_all {
        Analysis::all(true, verified)
    } else {
        Analysis::terms(verified, terms, msm)
    }
}

/// `handleDisjunction`, over the results of a disjunction's clauses that
/// must match at least `required` of them.
pub(super) fn disjunction(results: Vec<Analysis>, required: usize) -> Analysis {
    if results.iter().any(|r| r.unknown) {
        return Analysis::unknown();
    }
    if results.len() == 1 {
        return results.into_iter().next().unwrap_or_else(Analysis::unknown);
    }
    // ALLOC: one minimum a clause, bounded by the stored query.
    let mut clauses = Vec::with_capacity(results.len());
    let mut verified = true;
    let mut match_all_clauses = 0usize;
    let mut duplicates = false;
    // ALLOC: the union of the clauses' terms, bounded by the stored query.
    let mut terms = BTreeSet::new();
    for result in &results {
        if !result.verified || result.msm > 1 || (result.terms.len() > 1 && required > 1) {
            verified = false;
        }
        if result.match_all {
            match_all_clauses = match_all_clauses.saturating_add(1);
        }
        for term in &result.terms {
            if !terms.insert(term.clone()) {
                verified = false;
                duplicates = true;
            }
        }
        clauses.push(result.msm);
    }
    let match_all = match_all_clauses > 0 && match_all_clauses >= required;
    clauses.retain(|m| *m > 0);
    clauses.sort_unstable();
    let msm = if duplicates {
        // The lowest clause: a repeated term counts once in a document.
        match clauses.first() {
            Some(m) => *m,
            None => return Analysis::unknown(),
        }
    } else {
        let limit = clauses.len().min(required.max(1));
        clauses
            .iter()
            .take(limit)
            .fold(0usize, |s, m| s.saturating_add(*m))
    };
    if match_all {
        Analysis::all(true, verified)
    } else {
        Analysis::terms(verified, terms, msm)
    }
}
