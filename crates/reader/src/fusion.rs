//! Score fusion for the `hybrid` query: the normalization-processor's
//! normalisation and combination, over the hits every shard kept for each
//! sub-query.
//!
//! Ported from the neural-search plugin's `MinMaxScoreNormalizationTechnique`,
//! `L2ScoreNormalizationTechnique` and the three `*MeanScoreCombinationTechnique`s
//! (and their `ScoreCombinationUtil`), with the float arithmetic kept as the
//! plugin has it, so scores agree to the last bit. The stock fixtures are in
//! `fixtures/compat/hybrid`.
//!
//! The normalisation needs the extremes (or the norm) of a sub-query over
//! every shard, so it runs where the shards' answers meet; the combination is
//! then per document.

/// The most sub-queries a `hybrid` query holds.
pub const MAX_SUB_QUERIES: usize = 5;

/// The score a document gets from a sub-query it has no hit for.
const ZERO_SCORE: f32 = 0.0;

/// `MinMaxScoreNormalizer.MIN_SCORE`: what a normalised zero becomes.
const MIN_SCORE: f32 = 0.001;

/// How one sub-query's scores are brought to a common scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Normalization {
    /// `(score - min) / (max - min)` over the sub-query's hits on every shard.
    MinMax,
    /// `score / sqrt(sum of squares)` over the same hits.
    L2,
}

/// How a document's normalised scores become one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Combination {
    /// The weighted arithmetic mean.
    Arithmetic,
    /// The weighted geometric mean of the scores above zero.
    Geometric,
    /// The weighted harmonic mean of the scores above zero.
    Harmonic,
}

/// A normalization-processor's technique pair and the weights of its
/// combination.
#[derive(Clone, Debug, PartialEq)]
pub struct Fusion {
    /// The normalisation.
    pub normalization: Normalization,
    /// The combination.
    pub combination: Combination,
    /// One weight a sub-query, or none for 1.0 each.
    pub weights: Vec<f32>,
    /// A score-ranker-processor's `rank_constant`: when set, a document's
    /// score is the weighted sum of `1 / (rank_constant + rank)` over its
    /// ranks in the sub-queries (reciprocal rank fusion), and the
    /// normalisation and combination above are not used.
    pub rank_constant: Option<i32>,
    /// The search's `min_score`: a hit whose fused score is below it is
    /// dropped after the fusion, and the total counts the hits that remain.
    /// Set from the request, not by a processor.
    pub min_score: Option<f32>,
    /// Whether the search sorts by fields: the hits are then the sub-queries'
    /// own, ordered by the sort, and no score is fused. Set from the request.
    pub sorted: bool,
}

impl Default for Fusion {
    fn default() -> Self {
        Self {
            normalization: Normalization::MinMax,
            combination: Combination::Arithmetic,
            // ALLOC: one entry a sub-query or hit of the shards' windows, at most five times the pagination depth.
            weights: Vec::new(),
            rank_constant: None,
            min_score: None,
            sorted: false,
        }
    }
}

/// One shard's hits for a hybrid query: how many, and for each sub-query the
/// hits it kept as (hit number, raw score), best first.
#[derive(Clone, Debug, PartialEq)]
pub struct ShardLists {
    /// How many distinct hits the shard holds.
    pub hits: usize,
    /// One list a sub-query.
    pub lists: Vec<Vec<(usize, f32)>>,
    /// The shard's document number of each hit, which orders equal scores.
    pub docs: Vec<i32>,
}

impl Fusion {
    /// Checks the weights against the number of sub-queries, as the
    /// combination does when it runs.
    ///
    /// # Errors
    ///
    /// The plugin's message when weights are given and their number differs.
    pub fn check(&self, sub_queries: usize) -> Result<(), String> {
        if self.weights.is_empty() || self.weights.len() == sub_queries {
            return Ok(());
        }
        // ALLOC: one entry a sub-query or hit of the shards' windows, at most five times the pagination depth.
        Err(format!(
            "number of weights [{}] must match number of sub-queries [{sub_queries}] in hybrid query",
            self.weights.len()
        ))
    }

    /// The fused score of every hit of every shard, in shard and hit order.
    ///
    /// # Errors
    ///
    /// [`Self::check`]'s message.
    pub fn fuse(&self, shards: &[ShardLists], sub_queries: usize) -> Result<Vec<Vec<f32>>, String> {
        self.check(sub_queries)?;
        if let Some(constant) = self.rank_constant {
            return Ok(self.fuse_ranks(constant, shards, sub_queries));
        }
        let scale = self.scales(shards, sub_queries);
        // ALLOC: one score row a hit of the shards' windows, bounded by their pagination depth.
        let mut rows: Vec<Vec<[f32; MAX_SUB_QUERIES]>> = shards
            .iter()
            .map(|s| vec![[ZERO_SCORE; MAX_SUB_QUERIES]; s.hits])
            // ALLOC: one entry a sub-query or hit of the shards' windows, at most five times the pagination depth.
            .collect();
        for (shard, lists) in shards.iter().enumerate() {
            for (sub, list) in lists.lists.iter().enumerate() {
                for &(hit, raw) in list {
                    let normal = self.normalise(raw, scale.get(sub).copied().unwrap_or_default());
                    if let Some(slot) = rows
                        .get_mut(shard)
                        .and_then(|r| r.get_mut(hit))
                        .and_then(|r| r.get_mut(sub))
                    {
                        *slot = normal;
                    }
                }
            }
        }
        Ok(rows
            .into_iter()
            .map(|shard| {
                shard
                    .into_iter()
                    .map(|row| self.combine(row.get(..sub_queries).unwrap_or(&row)))
                    // ALLOC: one score a hit.
                    .collect()
            })
            // ALLOC: one list a shard.
            .collect())
    }

    /// Reciprocal rank fusion: a hit's rank in a sub-query is its place among
    /// every shard's hits for it, best score first, ties by document number
    /// and then shard (`RRFNormalizationTechnique`'s queue order).
    fn fuse_ranks(
        &self,
        constant: i32,
        shards: &[ShardLists],
        sub_queries: usize,
    ) -> Vec<Vec<f32>> {
        // ALLOC: one score row a hit of the shards' windows, bounded by their pagination depth.
        let mut rows: Vec<Vec<[f32; MAX_SUB_QUERIES]>> = shards
            .iter()
            .map(|s| vec![[ZERO_SCORE; MAX_SUB_QUERIES]; s.hits])
            // ALLOC: one list a shard.
            .collect();
        for sub in 0..sub_queries {
            // ALLOC: one entry a hit of the sub-query on every shard, at most the shards' pagination depth.
            let mut all: Vec<(f32, i32, usize, usize)> = Vec::new();
            for (shard, lists) in shards.iter().enumerate() {
                for &(hit, raw) in lists.lists.get(sub).map_or(&[][..], Vec::as_slice) {
                    let doc = lists.docs.get(hit).copied().unwrap_or_default();
                    all.push((raw, doc, shard, hit));
                }
            }
            all.sort_by(|a, b| {
                b.0.total_cmp(&a.0)
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| a.2.cmp(&b.2))
            });
            for (rank, &(_, _, shard, hit)) in all.iter().enumerate() {
                if let Some(slot) = rows
                    .get_mut(shard)
                    .and_then(|r| r.get_mut(hit))
                    .and_then(|r| r.get_mut(sub))
                {
                    *slot = score_for_rank(rank, constant);
                }
            }
        }
        rows.into_iter()
            .map(|shard| {
                shard
                    .into_iter()
                    .map(|row| self.combine_ranks(row.get(..sub_queries).unwrap_or(&row)))
                    // ALLOC: one score a hit.
                    .collect()
            })
            // ALLOC: one list a shard.
            .collect()
    }

    /// `RRFScoreCombinationTechnique.combine`: the weighted sum, which is not
    /// divided by the weights.
    fn combine_ranks(&self, scores: &[f32]) -> f32 {
        let (mut combined, mut weights) = (0.0_f32, 0.0_f32);
        for (sub, &score) in scores.iter().enumerate() {
            if score >= 0.0 {
                let weight = self.weight(sub);
                combined += score * weight;
                weights += weight;
            }
        }
        if weights == 0.0 { ZERO_SCORE } else { combined }
    }

    /// Each sub-query's extremes or norm over every shard.
    fn scales(&self, shards: &[ShardLists], sub_queries: usize) -> Vec<Scale> {
        // ALLOC: one entry a sub-query, at most five.
        let mut out = vec![Scale::start(); sub_queries];
        let mut sums = vec![0.0_f32; sub_queries];
        for shard in shards {
            for (sub, list) in shard.lists.iter().enumerate() {
                let (Some(scale), Some(sum)) = (out.get_mut(sub), sums.get_mut(sub)) else {
                    continue;
                };
                for &(_, score) in list {
                    scale.min = scale.min.min(score);
                    scale.max = scale.max.max(score);
                    *sum += score * score;
                }
            }
        }
        for (scale, sum) in out.iter_mut().zip(&sums) {
            #[allow(clippy::cast_possible_truncation)]
            {
                scale.norm = f64::from(*sum).sqrt() as f32;
            }
        }
        out
    }

    fn normalise(&self, score: f32, scale: Scale) -> f32 {
        match self.normalization {
            Normalization::L2 => {
                if scale.norm == 0.0 {
                    0.0
                } else {
                    score / scale.norm
                }
            }
            Normalization::MinMax => {
                if scale.max.total_cmp(&scale.min).is_eq() {
                    return 1.0;
                }
                let normal = (score - scale.min) / (scale.max - scale.min);
                if normal == 0.0 { MIN_SCORE } else { normal }
            }
        }
    }

    fn weight(&self, sub: usize) -> f32 {
        self.weights.get(sub).copied().unwrap_or(1.0)
    }

    fn combine(&self, scores: &[f32]) -> f32 {
        match self.combination {
            Combination::Arithmetic => {
                let (mut combined, mut weights) = (0.0_f32, 0.0_f32);
                for (sub, &score) in scores.iter().enumerate() {
                    if score >= 0.0 {
                        let weight = self.weight(sub);
                        combined += score * weight;
                        weights += weight;
                    }
                }
                if weights == 0.0 {
                    ZERO_SCORE
                } else {
                    combined / weights
                }
            }
            Combination::Geometric => {
                let (mut logs, mut weights) = (0.0_f32, 0.0_f32);
                for (sub, &score) in scores.iter().enumerate() {
                    if score <= 0.0 {
                        continue;
                    }
                    let weight = self.weight(sub);
                    weights += weight;
                    #[allow(clippy::cast_possible_truncation)]
                    {
                        logs = (f64::from(logs) + f64::from(weight) * f64::from(score).ln()) as f32;
                    }
                }
                if weights == 0.0 {
                    ZERO_SCORE
                } else {
                    #[allow(clippy::cast_possible_truncation)]
                    {
                        f64::from(logs / weights).exp() as f32
                    }
                }
            }
            Combination::Harmonic => {
                let (mut weights, mut harmonics) = (0.0_f32, 0.0_f32);
                for (sub, &score) in scores.iter().enumerate() {
                    if score <= 0.0 {
                        continue;
                    }
                    let weight = self.weight(sub);
                    weights += weight;
                    harmonics += weight / score;
                }
                if harmonics > 0.0 {
                    weights / harmonics
                } else {
                    ZERO_SCORE
                }
            }
        }
    }
}

/// `RRFScoreNormalizer.scoreForRank`: `1 / (constant + rank)` for the
/// zero-based `rank`, rounded to ten decimals in integer arithmetic.
fn score_for_rank(rank: usize, constant: i32) -> f32 {
    let place = i64::try_from(rank)
        .unwrap_or(i64::MAX)
        .saturating_add(i64::from(constant))
        .saturating_add(1);
    let scaled = 20_000_000_000_i64
        .saturating_add(place)
        .checked_div(place.saturating_mul(2))
        .unwrap_or(0);
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    {
        (scaled as f64 / 1.0e10) as f32
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Scale {
    min: f32,
    max: f32,
    norm: f32,
}

impl Scale {
    /// `Float.MAX_VALUE` and `Float.MIN_VALUE`, where the plugin starts its
    /// extremes.
    fn start() -> Self {
        Self {
            min: f32::MAX,
            max: 1.0e-45,
            norm: 0.0,
        }
    }
}

#[cfg(test)]
#[path = "fusion_tests.rs"]
mod tests;
