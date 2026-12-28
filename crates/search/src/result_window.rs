//! `index.max_result_window`, read from the settings an index opened with.

use crate::kind::IndexInfo;

/// `index.max_result_window` of `meta`: the most hits a search of this
/// index may ask for (`from + size`). The node's ceiling when the index sets
/// none or sets one that is not a whole number from 1 to that ceiling.
#[must_use]
pub fn max_result_window(meta: &impl IndexInfo) -> usize {
    use crate::search::MAX_RESULT_WINDOW;
    match meta.settings().value("index.max_result_window") {
        Some(text) => text
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|w| (1..=MAX_RESULT_WINDOW).contains(w))
            .unwrap_or(MAX_RESULT_WINDOW),
        None => MAX_RESULT_WINDOW,
    }
}
