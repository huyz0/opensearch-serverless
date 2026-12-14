//! An analyzer described by an `_analyze` request: a tokenizer, token
//! filters and char filters, each a name or an inline definition.

use lucene_analysis::Analyzer;

use super::{AnalysisError, PREFIX, Registry};

/// One component of an inline chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Component {
    /// A built-in component, by name.
    Name(String),
    /// A definition: its parameters (`type` included), as settings carry them.
    Definition(Vec<(String, Vec<String>)>),
}

/// The most components an inline chain may hold.
pub const MAX_INLINE: usize = 32;

pub(super) const NAME: &str = "_inline";

/// Builds the analyzer of `tokenizer`, `char_filters` and `filters`, by the
/// same resolver an index's settings go through.
///
/// # Errors
///
/// An [`AnalysisError`] for a component, type or parameter the resolver does
/// not know, a missing tokenizer, or more than [`MAX_INLINE`] components.
pub fn analyzer(
    tokenizer: Option<&Component>,
    char_filters: &[Component],
    filters: &[Component],
) -> Result<Analyzer, AnalysisError> {
    Registry::from_settings(&settings(tokenizer, char_filters, filters)?)?
        .take(NAME)
        .ok_or_else(|| AnalysisError::new("the inline analyzer was not built"))
}

/// The flat settings of the analyzer [`analyzer`] builds, named [`NAME`].
///
/// # Errors
///
/// As [`analyzer`], for a missing tokenizer or too many components.
pub(super) fn settings(
    tokenizer: Option<&Component>,
    char_filters: &[Component],
    filters: &[Component],
) -> Result<Vec<(String, Vec<String>)>, AnalysisError> {
    let tokenizer =
        tokenizer.ok_or_else(|| AnalysisError::new("an inline analysis needs a [tokenizer]"))?;
    if char_filters.len().saturating_add(filters.len()) > MAX_INLINE {
        return Err(AnalysisError::new(format!(
            "at most {MAX_INLINE} inline char filters and filters"
        )));
    }
    let mut settings: Vec<(String, Vec<String>)> = Vec::new();
    let tok = refer("tokenizer", 0, tokenizer, &mut settings);
    let chars: Vec<String> = char_filters
        .iter()
        .enumerate()
        .map(|(i, c)| refer("char_filter", i, c, &mut settings))
        .collect();
    let filts: Vec<String> = filters
        .iter()
        .enumerate()
        .map(|(i, c)| refer("filter", i, c, &mut settings))
        .collect();
    let head = format!("{PREFIX}analyzer.{NAME}");
    settings.push((format!("{head}.type"), vec!["custom".to_owned()]));
    settings.push((format!("{head}.tokenizer"), vec![tok]));
    if !chars.is_empty() {
        settings.push((format!("{head}.char_filter"), chars));
    }
    if !filts.is_empty() {
        settings.push((format!("{head}.filter"), filts));
    }
    Ok(settings)
}

/// The name `c` goes by in the settings, adding its definition when it has one.
fn refer(
    kind: &str,
    index: usize,
    c: &Component,
    settings: &mut Vec<(String, Vec<String>)>,
) -> String {
    match c {
        Component::Name(n) => n.clone(),
        Component::Definition(params) => {
            let name = format!("_inline_{kind}_{index}");
            for (k, v) in params {
                // ALLOC: one entry a parameter, inside the request's bound.
                settings.push((format!("{PREFIX}{kind}.{name}.{k}"), v.clone()));
            }
            name
        }
    }
}
