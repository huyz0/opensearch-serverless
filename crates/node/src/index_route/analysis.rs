//! The `index.analysis.*` settings of a create: which keys are the index's own
//! analyzers, and a check that builds every one of them.

use super::{is_pin_key, refuse};
use oss_rest::RestError;

/// Whether `key` is a setting of an analyzer the index defines: any analysis
/// setting but a pin's.
pub(super) fn is_custom_analysis_key(key: &str) -> bool {
    let Some(rest) = key.strip_prefix("index.analysis.") else {
        return false;
    };
    // `<kind>.<name>.<parameter>`; any other shape stays unread.
    let mut parts = rest.splitn(3, '.');
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (
            Some("analyzer" | "tokenizer" | "filter" | "char_filter" | "normalizer"),
            Some(_),
            Some(_)
        )
    ) && !is_pin_key(key)
}

/// What the 400 for an undefined name says: a keyword's normalizer is listed
/// by [`oss_doc::mapping::analyzers::NORMALIZER_PREFIX`] and the name after it.
pub(super) fn not_configured(name: &str) -> String {
    match name.strip_prefix(oss_doc::mapping::analyzers::NORMALIZER_PREFIX) {
        // ALLOC: error path; one message.
        Some(n) => format!("normalizer [{n}] not found for field"),
        // ALLOC: error path; one message.
        None => format!("analyzer [{name}] has not been configured in mappings"),
    }
}

/// The settings a create stores for its analyzers, and their names.
pub(super) type Analysis = (Vec<(String, String)>, Vec<String>);

/// The analysis settings of a create, checked by building every analyzer
/// they define: the members the descriptor stores (an array as the JSON
/// array it was given) and the names defined. A setting this node cannot
/// build is refused here, so no descriptor holds one.
pub(super) fn custom_analysis(
    settings: &[(String, Option<String>)],
) -> Result<Analysis, RestError> {
    let bad = |e: oss_doc::lucene::custom::AnalysisError| {
        refuse(400, "illegal_argument_exception", e.message().to_owned())
    };
    let flat = oss_doc::lucene::custom::flat_of_create(settings).map_err(bad)?;
    if flat.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let registry = oss_doc::lucene::custom::Registry::from_settings(&flat).map_err(bad)?;
    // ALLOC: one entry an analysis setting, bounded by the create's body.
    let members = settings
        .iter()
        .filter(|(k, _)| is_custom_analysis_key(k))
        .filter_map(|(k, v)| v.clone().map(|v| (k.clone(), v)))
        .collect();
    let names = registry
        .names()
        .map(str::to_owned)
        .chain(registry.normalizer_names().map(|n| {
            // ALLOC: one name a normalizer, at most MAX_ANALYZERS.
            format!("{}{n}", oss_doc::mapping::analyzers::NORMALIZER_PREFIX)
        }))
        .collect();
    Ok((members, names))
}
