//! The `format` of a `date` field when it names a `java.time` pattern, kept
//! beside the field so a range bound is read in it.

use std::collections::BTreeSet;
use std::sync::Arc;

use oss_doc::mapping::{Format, Formats};

use crate::mapping::Mapping;

/// A date field's formats and the text they were given as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DateFormats {
    /// The `format` as the mapping wrote it, as errors quote it.
    pub text: String,
    /// Each format of the `||` list, in order.
    pub formats: Formats,
}

impl DateFormats {
    /// The formats `text` names, when one of them is a pattern; the default
    /// and epoch formats alone are not kept.
    pub fn of(text: &str) -> Option<Arc<Self>> {
        let formats = Formats::parse(text)?;
        formats
            .0
            .iter()
            .any(|f| matches!(f, Format::Pattern(_)))
            .then(|| {
                Arc::new(DateFormats {
                    // ALLOC: one copy of a pattern format, at most MAX_FIELDS.
                    text: text.to_owned(),
                    formats,
                })
            })
    }
}

impl Mapping {
    /// The names of the date fields with a pattern format.
    pub fn pattern_date_names(&self) -> BTreeSet<&str> {
        // ALLOC: one entry a pattern date field, at most MAX_FIELDS.
        self.pattern_dates.iter().map(String::as_str).collect()
    }

    /// Whether any date field has a pattern format.
    pub fn has_pattern_dates(&self) -> bool {
        !self.pattern_dates.is_empty()
    }
}
