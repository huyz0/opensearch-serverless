//! The mapping limits an index may set, and how they are read from its
//! stored settings.

use super::json::{Json, parse};
use super::{DEPTH_LIMIT, NESTED_FIELDS_LIMIT, TOTAL_FIELDS_LIMIT};

/// `index.mapping.total_fields.limit`.
pub const TOTAL_FIELDS_KEY: &str = "index.mapping.total_fields.limit";
/// `index.mapping.depth.limit`.
pub const DEPTH_KEY: &str = "index.mapping.depth.limit";
/// `index.mapping.nested_fields.limit`.
pub const NESTED_FIELDS_KEY: &str = "index.mapping.nested_fields.limit";

/// `index.serverless.wildcard.block_shift`: the power of two of the documents in a
/// `wildcard` field's trigram block; final once the index exists.
pub const WILDCARD_BLOCK_SHIFT_KEY: &str = "index.serverless.wildcard.block_shift";
/// The largest `index.serverless.wildcard.block_shift`: lucene-rust's longest block.
pub const WILDCARD_BLOCK_SHIFT_CEILING: u8 = lucene_codecs::substring::MAX_BLOCK_SHIFT;

/// The largest `index.mapping.total_fields.limit` an index may set.
pub const TOTAL_FIELDS_CEILING: usize = 50_000;
/// The largest `index.mapping.depth.limit` an index may set: a mapping's JSON
/// tokenizer holds 64 levels and an object level takes two of them
/// (the object and its `properties`).
pub const DEPTH_CEILING: usize = 30;
/// The largest `index.mapping.nested_fields.limit` an index may set.
pub const NESTED_FIELDS_CEILING: usize = 10_000;

/// The least and most an index may set the limit `key` to.
#[must_use]
pub fn bounds(key: &str) -> (usize, usize) {
    match key {
        DEPTH_KEY => (1, DEPTH_CEILING),
        NESTED_FIELDS_KEY => (0, NESTED_FIELDS_CEILING),
        WILDCARD_BLOCK_SHIFT_KEY => (0, usize::from(WILDCARD_BLOCK_SHIFT_CEILING)),
        _ => (0, TOTAL_FIELDS_CEILING),
    }
}

/// The mapping limits an index may set, and the block size of its `wildcard`
/// fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The most fields, objects and multi-fields a mapping holds.
    pub total_fields: usize,
    /// The deepest object nesting, and the deepest document.
    pub depth: usize,
    /// The most `nested` objects a mapping holds.
    pub nested_fields: usize,
    /// The power of two of the documents in a `wildcard` field's block.
    pub wildcard_block_shift: u8,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            total_fields: TOTAL_FIELDS_LIMIT,
            depth: DEPTH_LIMIT,
            nested_fields: NESTED_FIELDS_LIMIT,
            wildcard_block_shift: lucene_codecs::substring::DEFAULT_BLOCK_SHIFT,
        }
    }
}

impl Limits {
    /// No limit: for a caller that replays documents the writer already
    /// admitted under the index's own limits.
    pub const UNBOUNDED: Limits = Limits {
        total_fields: usize::MAX,
        depth: usize::MAX,
        nested_fields: usize::MAX,
        wildcard_block_shift: lucene_codecs::substring::DEFAULT_BLOCK_SHIFT,
    };

    /// The limits of an index with these descriptor settings (JSON, flat or
    /// nested): each default where the index sets none or one that does not
    /// read as a whole number at least the least, and the ceiling where it is
    /// above it (a create refuses those; a restored stock index may carry one).
    pub fn of_settings(settings: &[u8]) -> Self {
        let mut limits = Self::default();
        let Ok(Json::Obj(members)) = parse(settings) else {
            return limits;
        };
        let read = |key: &str, min: usize, max: usize| -> Option<usize> {
            let text = match find(&members, key)? {
                Json::Str(t) | Json::Num(t) => t.trim(),
                _ => return None,
            };
            text.parse::<usize>()
                .ok()
                .filter(|v| *v >= min)
                .map(|v| v.min(max))
        };
        if let Some(v) = read(TOTAL_FIELDS_KEY, 0, TOTAL_FIELDS_CEILING) {
            limits.total_fields = v;
        }
        if let Some(v) = read(DEPTH_KEY, 1, DEPTH_CEILING) {
            limits.depth = v;
        }
        if let Some(v) = read(NESTED_FIELDS_KEY, 0, NESTED_FIELDS_CEILING) {
            limits.nested_fields = v;
        }
        if let Some(v) = read(
            WILDCARD_BLOCK_SHIFT_KEY,
            0,
            usize::from(WILDCARD_BLOCK_SHIFT_CEILING),
        ) {
            limits.wildcard_block_shift = u8::try_from(v).unwrap_or(limits.wildcard_block_shift);
        }
        limits
    }
}

use super::{Mapper, Mapping, MappingError, ParseOptions};

impl Mapping {
    /// As [`Mapping::parse_with`] (or [`Mapping::parse_pinned`] when `pinned`), checking
    /// `limits` instead of the defaults; the mapping keeps them.
    ///
    /// # Errors
    ///
    /// As [`Mapping::parse`].
    pub fn parse_limited(
        text: &[u8],
        options: ParseOptions,
        pinned: bool,
        limits: Limits,
    ) -> Result<Self, MappingError> {
        Self::parse_inner(text, options, pinned, false, None, limits)
    }

    /// This mapping with `limits` for the merges into it and the documents
    /// parsed against it; a stored mapping was checked when it was accepted.
    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// The limits this mapping keeps.
    pub fn limits(&self) -> Limits {
        self.limits
    }

    pub(super) fn check_limits(&self) -> Result<(), MappingError> {
        let mut count = 0usize;
        let mut too_deep: Option<String> = None;
        self.root.walk("", &mut |name, mapper| {
            count = count.saturating_add(1);
            match mapper {
                Mapper::Leaf(leaf) => count = count.saturating_add(leaf.multi_fields().len()),
                Mapper::Object(_) => {
                    let depth = name.matches('.').count().saturating_add(2);
                    if depth > self.limits.depth && too_deep.is_none() {
                        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                        too_deep = Some(name.to_owned());
                    }
                }
            }
        });
        if count > self.limits.total_fields {
            // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
            return Err(MappingError::illegal_argument(&format!(
                "Limit of total fields [{}] has been exceeded",
                self.limits.total_fields
            )));
        }
        if self.nested_paths().len() > self.limits.nested_fields {
            // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
            return Err(MappingError::illegal_argument(&format!(
                "Limit of nested fields [{}] has been exceeded",
                self.limits.nested_fields
            )));
        }
        if let Some(path) = too_deep {
            // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
            return Err(MappingError::illegal_argument(&format!(
                "Limit of mapping depth [{}] has been exceeded due to object field [{path}]",
                self.limits.depth
            )));
        }
        Ok(())
    }
}

/// The member `key` of settings JSON, flat (`"index.a.b"`) or nested.
fn find<'a>(settings: &'a [(String, Json)], key: &str) -> Option<&'a Json> {
    if let Some((_, v)) = settings.iter().find(|(k, _)| k == key) {
        return Some(v);
    }
    let mut members = settings;
    let mut parts = key.split('.').peekable();
    while let Some(part) = parts.next() {
        let (_, value) = members.iter().find(|(k, _)| k == part)?;
        if parts.peek().is_none() {
            return Some(value);
        }
        match value {
            Json::Obj(inner) => members = inner,
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_flat_or_nested_set_each_limit_and_bad_ones_keep_the_default() {
        let flat = Limits::of_settings(
            br#"{"index.mapping.total_fields.limit":"2000","index.mapping.depth.limit":3,"index.mapping.nested_fields.limit":"7"}"#,
        );
        assert_eq!(
            flat,
            Limits {
                total_fields: 2000,
                depth: 3,
                nested_fields: 7,
                ..Limits::default()
            }
        );
        let nested =
            Limits::of_settings(br#"{"index":{"mapping":{"total_fields":{"limit":"5"}}}}"#);
        assert_eq!(
            nested,
            Limits {
                total_fields: 5,
                ..Limits::default()
            }
        );
        for bad in [
            &br#"{"index.mapping.depth.limit":"0"}"#[..],
            br#"{"index.mapping.total_fields.limit":"-1"}"#,
            br#"{"index.mapping.nested_fields.limit":"x"}"#,
            br#"{"index.mapping.nested_fields.limit":true}"#,
            b"not json",
            b"",
        ] {
            assert_eq!(Limits::of_settings(bad), Limits::default(), "{bad:?}");
        }
        assert_eq!(
            Limits::of_settings(br#"{"index.mapping.total_fields.limit":"0"}"#).total_fields,
            0
        );
        // A restored stock index may carry a value above the ceiling: held at it.
        let high = Limits::of_settings(
            br#"{"index.mapping.total_fields.limit":"1000000","index.mapping.depth.limit":"500","index.mapping.nested_fields.limit":"99999"}"#,
        );
        assert_eq!(
            high,
            Limits {
                total_fields: 50_000,
                depth: 30,
                nested_fields: 10_000,
                ..Limits::default()
            }
        );
    }

    #[test]
    fn the_wildcard_block_shift_is_read_bounded_and_defaults_to_the_codec_size() {
        assert_eq!(Limits::default().wildcard_block_shift, 5);
        let read = |text: &[u8]| Limits::of_settings(text).wildcard_block_shift;
        assert_eq!(read(br#"{"index.serverless.wildcard.block_shift":"2"}"#), 2);
        assert_eq!(
            read(br#"{"index":{"serverless":{"wildcard":{"block_shift":0}}}}"#),
            0
        );
        // Above the longest block is held at it; a value that is no number keeps the default.
        assert_eq!(
            read(br#"{"index.serverless.wildcard.block_shift":"99"}"#),
            10
        );
        assert_eq!(read(br#"{"index.serverless.wildcard.block_shift":"x"}"#), 5);
        assert_eq!(
            read(br#"{"index.serverless.wildcard.block_shift":"-1"}"#),
            5
        );
    }
}
