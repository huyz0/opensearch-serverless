//! The normalizer of a keyword field the `fields` API reads: the value as the
//! field's normalizer writes it (`KeywordFieldMapper.normalizeValue`).

use std::io;
use std::sync::Arc;

/// The normalizer of a keyword field: the built-in `lowercase`, or one the
/// index defines.
#[derive(Clone)]
pub struct Normalize {
    pub(super) name: String,
    pub(super) registry: Option<Arc<oss_doc::lucene::custom::Registry>>,
}

impl std::fmt::Debug for Normalize {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Normalize({})", self.name)
    }
}

impl PartialEq for Normalize {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && match (&self.registry, &other.registry) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }
}

impl Eq for Normalize {}

impl Normalize {
    /// `text` as the normalizer writes a value
    /// (`KeywordFieldMapper.normalizeValue`).
    pub(super) fn apply(&self, text: &str) -> io::Result<String> {
        if self.name == "lowercase" {
            return Ok(oss_doc::lowercase::simple(text));
        }
        let analyzer = self
            .registry
            .as_deref()
            .and_then(|r| r.normalizer(&self.name))
            .ok_or_else(|| io::Error::other("a [fields] normalizer the index does not define"))?;
        oss_doc::lucene::custom::normalize(analyzer, text)
            // ALLOC: error path; one message.
            .map_err(|e| io::Error::other(e.message().to_owned()))
    }
}
