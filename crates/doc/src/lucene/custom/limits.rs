//! The index settings that bound what an analysis definition may span.

use super::AnalysisError;
use super::table::{MAX_NGRAM_DIFF, MAX_SHINGLE_DIFF};

/// `index.max_ngram_diff` and `index.max_shingle_diff`, OpenSearch's
/// defaults unless the index sets them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Limits {
    pub(super) ngram_diff: i64,
    pub(super) shingle_diff: i64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            ngram_diff: MAX_NGRAM_DIFF,
            shingle_diff: MAX_SHINGLE_DIFF,
        }
    }
}

impl Limits {
    /// The index settings that widen what an ngram or shingle definition
    /// may span.
    pub(super) const KEYS: [&'static str; 2] = ["index.max_ngram_diff", "index.max_shingle_diff"];

    /// Reads them from `settings`; any other key is left alone.
    pub(super) fn read(settings: &[(String, Vec<String>)]) -> Result<Self, AnalysisError> {
        let mut out = Self::default();
        for (key, values) in settings {
            let into = match key.as_str() {
                "index.max_ngram_diff" => &mut out.ngram_diff,
                "index.max_shingle_diff" => &mut out.shingle_diff,
                _ => continue,
            };
            *into = values
                .first()
                .and_then(|v| v.parse::<i32>().ok())
                .filter(|v| *v >= 0)
                .map(i64::from)
                .ok_or_else(|| {
                    AnalysisError::new(format!("[{key}] must be a whole number of at least 0"))
                })?;
        }
        Ok(out)
    }

    /// What `index.max_shingle_diff` bounds: `max - min`, plus one when the
    /// filter emits unigrams, which it does unless `output_unigrams` is
    /// `false`, as Java counts it.
    pub(super) fn shingle_span(min: i64, max: i64, output_unigrams: Option<&Vec<String>>) -> i64 {
        let unigrams = output_unigrams
            .and_then(|v| v.first())
            .is_none_or(|v| v != "false");
        max.saturating_sub(min).saturating_add(i64::from(unigrams))
    }
}
